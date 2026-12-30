//! GPU tests for UI, sprites, circles, panels, text, canvas, outlines, grids, lines, and batches.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::FRAC_PI_6;
use std::f32::consts::PI;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_renderer::{
    Circle, DrawCounts, Draws, EguiFrame, Glyph, Grid, GridLines, KeptSprite, KeptSprites, Line,
    Map, MeshDraw, Mipmaps, Outline, Panel, PixelPick, Pose, Projection, RenderData, RenderLight,
    RenderLightKind, Renderer, Sampler, Sprite, Texels, Texture, Tonemapper, Viewpoint, Viewport,
};

use crate::support::*;

/// A window of egui widgets against its reference.
///
/// The UI's pipeline is made by the first frame with a UI, so frames without one make none.
pub(crate) fn ui_matches_its_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let draws = Draws::default();
    let data = stores.data(filling([WIDTH, HEIGHT]), Viewpoint::default(), &draws);
    render_without_ui(&mut renderer, data);
    assert_eq!(renderer.ui_pipelines(), 0, "a frame without UI made one");

    let egui = egui::Context::default();
    // No animation, so the first frames show the window as it stays.
    egui.global_style_mut(|style| style.animation_time = 0.0);
    let mut value = 0.25;
    // egui sizes a new window from the frame before: the second is the first settled.
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(WIDTH as f32, HEIGHT as f32),
            )),
            time: Some(0.0),
            ..Default::default()
        };
        let mut output = egui.run_pass(input, |ctx| {
            egui::Window::new("GGEngine")
                .fixed_pos([16.0, 16.0])
                .show(ctx, |ui| {
                    ui.label("Rendered by gg-renderer");
                    let _ = ui.button("A button");
                    ui.add(egui::Slider::new(&mut value, 0.0..=1.0));
                });
        });
        let primitives = egui.tessellate(output.shapes, output.pixels_per_point);
        let ui = EguiFrame {
            primitives: &primitives,
            textures: &mut output.textures_delta,
            pixels_per_point: output.pixels_per_point,
        };
        let data = stores.data(filling([WIDTH, HEIGHT]), Viewpoint::default(), &draws);
        assert!(
            renderer.render_with_ui(data, ui, &mut []).expect("a frame"),
            "an offscreen image can always be rendered into"
        );
    }
    assert_eq!(renderer.ui_pipelines(), 1, "the UI's frames made one");
    check(renderer, "ui", WIDTH, HEIGHT);
}

/// Sprites of a 4 by 4 sheet against their reference.
///
/// The sprites show the sheet whole, a quarter, flipped, tiled 3 by 2 and tinted half
/// transparent. One sprite has only a color. What shows a fault:
///
/// - a color per texel: coordinates flipped, turned or misplaced change hundreds of pixels;
/// - a half transparent quarter: alpha dropped changes hundreds more;
/// - the color-only sprite, the white texture tinted: a tint dropped, or another default, shows.
pub(crate) fn sprites_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // sRGB, red growing rightward, green downward; the bottom left quarter half transparent.
    let sheet: Vec<u8> = (0..16)
        .flat_map(|i| {
            let (x, y) = (i % 4, i / 4);
            let alpha = if x < 2 && y >= 2 { 128 } else { 255 };
            [40 + 60 * x, 40 + 60 * y, 120, alpha]
        })
        .collect();
    let sheet = stores.textures.add("sheet", [4, 4], &sheet, Mipmaps::None);
    let sheet = sheet.expect("a texture");
    // Every sprite's edges fall between pixels.
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let whole = Sprite {
        texture: Some(sheet),
        sampler: Sampler::NearestClamp,
        ..Sprite::default()
    };
    let mut draws = Draws::default();
    // Along the top, 60 pixels across: 15 pixels a texel whole, 30 the quarter.
    draws.push_sprite(place([-2.0, 1.0], [1.5, 1.5]), whole);
    let quarter = Sprite {
        rect: [Vec2::new(0.5, 0.0), Vec2::new(1.0, 0.5)],
        ..whole
    };
    draws.push_sprite(place([0.0, 1.0], [1.5, 1.5]), quarter);
    let flipped = Sprite {
        rect: [Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)],
        ..whole
    };
    draws.push_sprite(place([2.0, 1.0], [1.5, 1.5]), flipped);
    // Tiled 8 pixels a texel, so no pixel's center is on a texel's edge; the tinted one over the
    // orange's right third, 20 pixels.
    let tiled = Sprite {
        rect: [Vec2::ZERO, Vec2::new(3.0, 2.0)],
        sampler: Sampler::NearestRepeat,
        ..whole
    };
    draws.push_sprite(place([-1.75, -1.0], [2.4, 1.6]), tiled);
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    draws.push_sprite(place([0.5, -1.0], [1.5, 1.5]), orange);
    let tinted = Sprite {
        color: Vec4::new(0.3, 0.8, 1.0, 0.5),
        ..whole
    };
    draws.push_sprite(place([1.5, -1.0], [1.5, 1.5]), tinted);
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "sprites", WIDTH, HEIGHT);
}

/// Kept sprites draw as sprites at the transforms their records blend to, at the frame's alpha.
///
/// Each moves, turns and grows between its two poses, with its sheet's quarter and a tint. Drawn
/// at alpha 0.25, then again at 0.75 with no record set between, they match sprites pushed at the
/// blended transforms within a level a channel. So a frame between ticks moves them by its alpha
/// alone. A slot never set draws nothing.
pub(crate) fn kept_sprites_draw_as_sprites_between_ticks() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 120;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 3.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let sheet: Vec<u8> = (0..16)
        .flat_map(|i| [40 + 60 * (i % 4), 40 + 60 * (i / 4), 120, 255])
        .collect();
    let sheet = stores.textures.add("sheet", [4, 4], &sheet, Mipmaps::None);
    let sprite = Sprite {
        texture: Some(sheet.expect("a texture")),
        rect: [Vec2::new(0.5, 0.0), Vec2::new(1.0, 0.5)],
        sampler: Sampler::NearestClamp,
        color: Vec4::new(1.0, 0.8, 0.6, 1.0),
        ..Sprite::default()
    };
    let pose = |x: f32, turn: f32, size: f32| Pose {
        translation: Vec3::new(x, 0.0, 0.0),
        rotation: Quat::from_rotation_z(turn),
        scale: Vec3::new(size, size, 1.0),
    };
    let records = [
        KeptSprite::new(pose(-1.5, 0.0, 0.8), pose(-0.5, 0.6, 1.0), &sprite, 7),
        KeptSprite::new(pose(1.5, -0.4, 0.6), pose(1.0, 0.0, 0.9), &sprite, 8),
    ];
    let mut kept = KeptSprites::default();
    for (slot, record) in [(3, records[0]), (9, records[1])] {
        assert!(kept.set(slot, record));
    }
    for alpha in [0.25, 0.75] {
        let mut placed = Draws::default();
        placed.set_kept_alpha(alpha);
        placed.extend_kept_sprites(&mut stores.shaders, [3, 9, 5].into_iter());
        let mut pushed = Draws::default();
        for record in &records {
            pushed.push_sprite(record.transform(alpha), sprite);
        }
        let mut shown = Vec::new();
        for draws in [&placed, &pushed] {
            for _ in 0..3 {
                stores.uploads.take_kept_sprites(&mut kept);
                let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, draws);
                render_without_ui(&mut renderer, data);
            }
            shown.push(frame_pixels(&mut renderer));
        }
        let most = (shown[0].iter().zip(&shown[1]))
            .map(|(a, b)| a.abs_diff(*b))
            .max();
        assert!(
            most <= Some(1),
            "at alpha {alpha}, a channel differs by {most:?}"
        );
        let drawn = (shown[0].chunks(4))
            .filter(|pixel| pixel[..3] != shown[0][..3])
            .count();
        assert!(
            drawn > 1000,
            "at alpha {alpha}, {drawn} pixels show sprites"
        );
    }
    shut_down(renderer);
}

/// Lit sprites shade by the frame's lights, facing as their normal maps bend them.
///
/// - Of three texels tilted left, flat and right, under a light from the right, the right is
///   brightest and the left darkest.
/// - A normal map bends a sprite's normals alike at any size: the left tilt shades the same on a
///   sprite a unit wide as on one three wide.
/// - A metallic gray of the surface map shades darker than the dielectric under the same light:
///   a metal diffuses nothing.
/// - An unlit sprite of the same color shows its color, and a lit one shows it without lights.
pub(crate) fn lit_sprites_shade_by_their_normals_and_surfaces() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 80;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 20 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // Normals tilted 0.6 left, flat, and 0.6 right, as their bytes store them.
    let tilt = |x: f32| [((x * 0.5 + 0.5) * 255.0).round() as u8, 128, 255, 255];
    let normals: Vec<u8> = [-0.6, 0.0, 0.6].into_iter().flat_map(tilt).collect();
    let normals = stores
        .textures
        .add("normals", [3, 1], &normals, Texels::Map(Map::Normal));
    let normals = normals.expect("a texture");
    // Unoccluded, half rough, wholly metallic.
    let metal = stores.textures.add(
        "metal",
        [1, 1],
        &[255, 128, 255, 255],
        Texels::Map(Map::MetallicRoughness),
    );
    let metal = metal.expect("a texture");
    // White, the normal map's size: the maps are sampled where the texture's texels are.
    let white = stores
        .textures
        .add("white", [3, 1], &[255; 12], Mipmaps::None);
    let white = white.expect("a texture");
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let lit = Sprite {
        color: gray,
        texture: Some(white),
        lit: true,
        normal_map: Some(normals),
        sampler: Sampler::NearestClamp,
        ..Sprite::default()
    };
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let mut draws = Draws::default();
    // Across the top: the three tilts, 20 pixels each, from x -1.5 to 1.5.
    draws.push_sprite(place([0.0, 1.0], [3.0, 1.0]), lit);
    // At the top left, the left tilt alone, on a sprite a unit wide.
    let leftward = stores
        .textures
        .add("leftward", [1, 1], &tilt(-0.6), Texels::Map(Map::Normal));
    let leftward = Sprite {
        normal_map: Some(leftward.expect("a texture")),
        ..lit
    };
    draws.push_sprite(place([-3.0, 1.0], [1.0, 1.0]), leftward);
    // Along the bottom: flat dielectric, flat metal, unlit.
    let flat = Sprite {
        normal_map: None,
        ..lit
    };
    draws.push_sprite(place([-2.5, -1.0], [1.0, 1.0]), flat);
    let metallic = Sprite {
        surface_map: Some(metal),
        ..flat
    };
    draws.push_sprite(place([-0.5, -1.0], [1.0, 1.0]), metallic);
    let unlit = Sprite {
        color: gray,
        ..Sprite::default()
    };
    draws.push_sprite(place([1.5, -1.0], [1.0, 1.0]), unlit);
    // From the right and in front, shining down and to the left.
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(-1.0, 0.0, -1.0).normalize(),
        color: Vec3::splat(PI),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = |renderer: &mut Renderer| {
        renderer
            .read_back()
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back")
    };
    let pixels = frame(&mut renderer);
    // A unit's middle: pixel x 80 + 20 * x, y 40 - 20 * y.
    let at = |x: f32, y: f32| {
        pixel_at(
            &pixels,
            WIDTH,
            [(80.0 + 20.0 * x) as u32, (40.0 - 20.0 * y) as u32],
        )
    };
    let [left, middle, right] = [-1.0, 0.0, 1.0].map(|x| at(x, 1.0)[0]);
    assert!(left < middle && middle < right, "{left} {middle} {right}");
    let narrow = at(-3.0, 1.0)[0];
    assert!(
        narrow.abs_diff(left) <= 1,
        "a sprite's size bends its normals: the left tilt shades {narrow} a unit wide, {left} three"
    );
    let [dielectric, metallic, unlit] = [-2.5, -0.5, 1.5].map(|x| at(x, -1.0));
    // A byte of 128 is 1/255 off flat.
    let flat_like = dielectric[0].abs_diff(middle) <= 1;
    assert!(
        flat_like,
        "a flat sprite shades as a flat normal: {dielectric:?} {middle}"
    );
    assert!(metallic[0] < dielectric[0], "{metallic:?} {dielectric:?}");
    let half = encoded(0.5);
    assert!(close(unlit, [half, half, half, 255]), "{unlit:?}");
    // Without lights, a lit sprite shows its color as an unlit one does.
    stores.lights.clear();
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let pixels = frame(&mut renderer);
    let at = |x: f32, y: f32| {
        pixel_at(
            &pixels,
            WIDTH,
            [(80.0 + 20.0 * x) as u32, (40.0 - 20.0 * y) as u32],
        )
    };
    assert_eq!(at(-2.5, -1.0), at(1.5, -1.0), "unlit without lights");
    shut_down(renderer);
}

/// A soft-edged disc whose transparent pixels are black, as art tools leave them, draws as the same
/// disc of one color throughout, once [`clear_rims`] has passed over it.
///
/// Over a bright ground, turned: enlarged, shrunk, and shrunk to its second level and past. As the
/// file holds it, each shows a dark rim.
pub(crate) fn soft_edges_over_black_pixels_draw_without_rims() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    const SIDE: usize = 32;
    const COLOR: [u8; 3] = [255, 200, 80];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let disc = |clear: [u8; 3]| -> Vec<u8> {
        let texel = |i: usize| {
            let from = |at: usize| at as f32 - (SIDE as f32 - 1.0) * 0.5;
            let past = Vec2::new(from(i % SIDE), from(i / SIDE)).length() - 11.0;
            let alpha = ((0.5 - past).clamp(0.0, 1.0) * 255.0).round() as u8;
            let [r, g, b] = if alpha > 0 { COLOR } else { clear };
            [r, g, b, alpha]
        };
        (0..SIDE * SIDE).flat_map(texel).collect()
    };
    // Columns: as the file holds it, cleared, and in one color. Whole pixels apart, so each
    // samples alike. Rows: enlarged by 1.3, then shrunk to 0.6 and, by its levels, 0.3.
    let mut draws = Draws::default();
    draws.push_sprite(
        Mat4::from_scale(Vec3::new(6.0, 4.0, 1.0)),
        Sprite {
            color: Vec4::new(0.9, 0.95, 1.0, 1.0),
            ..Sprite::default()
        },
    );
    for (column, clear, clears) in [(0, [0; 3], false), (1, [0; 3], true), (2, COLOR, false)] {
        for (y, scale, mipmaps) in [
            (0.95, 1.3, Mipmaps::None),
            (-0.5, 0.6, Mipmaps::None),
            (-1.4, 0.3, Mipmaps::AlphaWeighted),
        ] {
            let (mut pixels, size) = (disc(clear), [SIDE as u32; 2]);
            let texels = Texels::Color(mipmaps);
            gg_renderer::add_levels(&mut pixels, size, texels);
            if clears {
                gg_renderer::clear_rims(&mut pixels, size);
            }
            let texture = stores
                .textures
                .add("disc", size, pixels, texels.with_levels());
            let place = Vec3::new(column as f32 * 2.0 - 2.0, y, 0.1);
            let side = scale * SIDE as f32 / 40.0;
            let transform = Mat4::from_translation(place)
                * Mat4::from_rotation_z(FRAC_PI_6)
                * Mat4::from_scale(Vec3::new(side, side, 1.0));
            let sprite = Sprite {
                texture: Some(texture.expect("a texture")),
                ..Sprite::default()
            };
            draws.push_sprite(transform, sprite);
        }
    }
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let pixels = renderer
        .read_back()
        .expect("the frame's pixels")
        .expect("headless readback");
    // The most that a channel of `column`'s discs differs from the last column's, by row.
    let off = |column: u32| {
        [0..70, 70..120, 120..HEIGHT].map(|rows| {
            let at = |x, y| pixel_at(&pixels, WIDTH, [x, y]);
            let pixel = |y, x| {
                let (got, want) = (at(column * 80 + x, y), at(160 + x, y));
                (got.iter().zip(want))
                    .map(|(&got, want)| got.abs_diff(want))
                    .max()
            };
            rows.flat_map(|y| (0..80).map(move |x| (y, x)))
                .filter_map(|(y, x)| pixel(y, x))
                .max()
                .expect("pixels")
        })
    };
    let (rims, cleared) = (off(0), off(1));
    assert!(
        rims.iter().all(|&off| off >= 12),
        "as the file holds it: {rims:?}"
    );
    assert!(cleared.iter().all(|&off| off <= 1), "cleared: {cleared:?}");
    shut_down(renderer);
}

/// Lit sprites filter normal-map specular peaks across sub-pixel camera motion, and mipmapped
/// sub-rectangles with a 2-pixel gutter stay free of neighbor-cell bleed when heavily minified.
pub(crate) fn lit_sprite_bevels_stay_steady_and_subrects_do_not_bleed() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();

    // 16x16 glossy iron sprite with a 1-texel vertical bevel at x = 8 pointing along the halfway
    // vector of a directional light from (-0.9, 0, 0.435): H = (-0.531, 0, 0.847).
    let base = stores
        .textures
        .add(
            "iron",
            [16, 16],
            [180, 180, 190, 255].repeat(256),
            Mipmaps::None,
        )
        .expect("a texture");
    let mut normal_pixels = vec![0u8; 16 * 16 * 4];
    for y in 0..16 {
        for x in 0..16 {
            let at = (y * 16 + x) * 4;
            let texel = if x == 8 {
                [60, 128, 234, 255]
            } else {
                [128, 128, 255, 255]
            };
            normal_pixels[at..at + 4].copy_from_slice(&texel);
        }
    }
    let normals = stores
        .textures
        .add("bevel", [16, 16], &normal_pixels, Texels::Map(Map::Normal))
        .expect("a texture");
    let surface = stores
        .textures
        .add(
            "glossy",
            [16, 16],
            [255, 77, 242, 255].repeat(256),
            Texels::Map(Map::MetallicRoughness),
        )
        .expect("a texture");
    let mut draws = Draws::default();
    draws.push_sprite(
        Mat4::IDENTITY,
        Sprite {
            texture: Some(base),
            lit: true,
            normal_map: Some(normals),
            surface_map: Some(surface),
            ..Sprite::default()
        },
    );
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(0.9, 0.0, -0.435).normalize(),
        color: Vec3::new(1.0, 0.56, 0.16) * 2.4,
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let viewport = filling([SIZE, SIZE]);
    let mut min_peak = u8::MAX;
    let mut max_peak = 0u8;
    // Ortho height 4.0 at 64 px -> 16 px/unit (1:1 with the 16x16 texture). Shift across 1 pixel.
    let pixel_world = 4.0 / SIZE as f64;
    for step in 0..8 {
        let viewpoint = Viewpoint {
            position: DVec3::new(step as f64 / 8.0 * pixel_world, 0.0, 2.0),
            projection: Projection::Orthographic {
                height: 4.0,
                near: 0.1,
                far: 10.0,
            },
            ..Viewpoint::default()
        };
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let pixels = renderer
            .read_back()
            .expect("the frame's pixels")
            .expect("headless readback");
        let peak = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[0])
            .max()
            .unwrap_or(0);
        min_peak = min_peak.min(peak);
        max_peak = max_peak.max(peak);
    }
    let swing = max_peak - min_peak;
    assert!(
        swing <= 30,
        "1-texel metallic bevel flickered across sub-pixel camera shifts: red peak {min_peak}..{max_peak} (swing {swing})"
    );

    // Part B: 2-cell mipmapped sheet (68x34, two 30x30 cells with 2-px gutters): green left, red
    // right. Minifying the left cell to 4x4 screen pixels must not bleed red from the right cell.
    let mut sheet = vec![0u8; 68 * 34 * 4];
    for y in 0..34 {
        for x in 0..68 {
            let at = (y * 68 + x) * 4;
            let color = if x < 34 {
                [0, 220, 0, 255]
            } else {
                [220, 0, 0, 255]
            };
            sheet[at..at + 4].copy_from_slice(&color);
        }
    }
    let atlas = stores
        .textures
        .add("atlas", [68, 34], &sheet, Mipmaps::AlphaWeighted)
        .expect("a texture");
    let mut draws = Draws::default();
    draws.push_sprite(
        Mat4::from_scale(Vec3::new(0.25, 0.25, 1.0)),
        Sprite {
            texture: Some(atlas),
            rect: [
                Vec2::new(2.0 / 68.0, 2.0 / 34.0),
                Vec2::new(32.0 / 68.0, 32.0 / 34.0),
            ],
            ..Sprite::default()
        },
    );
    stores.lights.clear();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 2.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 0.1,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let pixels = renderer
        .read_back()
        .expect("the frame's pixels")
        .expect("headless readback");
    let mut max_red = 0u8;
    let mut max_green = 0u8;
    for y in 30..34 {
        for x in 30..34 {
            let p = pixel_at(&pixels, SIZE, [x, y]);
            max_red = max_red.max(p[0]);
            max_green = max_green.max(p[1]);
        }
    }
    assert!(
        max_red == 0 && max_green > 150,
        "minified sub-rect bled across gutter: max_red={max_red}, max_green={max_green}"
    );
    shut_down(renderer);
}

/// Four abutting tiles meet at a pixel center as the camera eases past it. Their sheet puts
/// the colors in a different order. The pixel takes equal shares of all four at the crossing.
pub(crate) fn a_settling_camera_filters_shared_tile_edges() {
    let mut renderer = renderer(64, 64);
    let mut stores = Stores::default();
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255; 4],
    ];
    let row: Vec<u8> = colors.iter().flat_map(|c| c.repeat(68)).collect();
    let sheet = stores
        .textures
        .add("tiles", [272, 68], row.repeat(68), Mipmaps::AlphaWeighted)
        .expect("a sheet");
    let mut draws = Draws::default();
    draws.fill_tiles(5, |mut slots| {
        for (i, cell) in [2, 0, 3, 1].into_iter().enumerate() {
            let x = (i % 2) as f32 - 0.5;
            let y = 0.5 - (i / 2) as f32;
            let uv = Vec2::new((cell * 68 + 2) as f32, 2.0);
            let sprite = Sprite {
                texture: Some(sheet),
                rect: [uv, uv + 64.0].map(|v| v / Vec2::new(272.0, 68.0)),
                ..Sprite::default()
            };
            let at = Mat4::from_translation(Vec3::new(x, y, 0.0));
            slots.set(i + usize::from(i > 0), at, &sprite, 1);
            if i == 0 {
                // A transparent object over the first tile must leave the join under it intact.
                let object = Sprite {
                    color: Vec4::ZERO,
                    ..sprite
                };
                slots.set(1, at, &object, 2);
            }
        }
    });
    let viewport = filling([64; 2]);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        Viewpoint::default(),
        &draws,
    );
    for scale in [1.0, 0.5] {
        let frames = [-0.01, 0.01].map(|shift| {
            let offset = (0.5 + shift) / (32.0 * scale);
            let viewpoint = Viewpoint {
                position: DVec3::new(-offset, offset, 0.0),
                ..Viewpoint::default()
            };
            let data = RenderData {
                render_scale: scale as f32,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            frame_pixels(&mut renderer)
        });
        for frame in &frames {
            let at = |x, y| pixel_at(frame, 64, [x, y]);
            assert_eq!(at(16, 16), colors[2], "inside the tile");
            if scale == 1.0 {
                for (point, expected) in [
                    ([32, 32], [188; 3]),
                    ([32, 16], [188, 0, 188]),
                    ([16, 32], [188, 188, 255]),
                ] {
                    let got = pixel_at(frame, 64, point);
                    assert!(
                        (0..3).all(|i| got[i].abs_diff(expected[i]) <= 5),
                        "{point:?}: {got:?}"
                    );
                }
            }
        }
        let [before, after] = frames;
        let peak = region(&before, 64, [8; 2], [48; 2])
            .into_iter()
            .zip(region(&after, 64, [8; 2], [48; 2]))
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        assert!(
            peak <= 10,
            "a 0.02-pixel move changed a join by {peak} at {scale}"
        );
    }
    shut_down(renderer);
}

/// A sliver of an emissive tile must fade gradually as the camera settles.
/// The neighboring pixels together keep the tile's light in the unclipped channel.
pub(crate) fn glowing_tile_edges_fade_without_flashing() {
    let mut renderer = renderer(64, 64);
    let mut stores = Stores::default();
    let mut draws = Draws::default();
    draws.fill_tiles(2, |mut slots| {
        let colors = [Vec4::new(2.0, 0.5, 0.0, 1.0), Vec4::W];
        for (i, color) in colors.into_iter().enumerate() {
            let at = Mat4::from_translation(Vec3::new(i as f32 - 0.5, 0.0, 0.0));
            slots.set(
                i,
                at,
                &Sprite {
                    color,
                    ..Sprite::default()
                },
                1,
            );
        }
    });
    let [before, after] = [-0.01, 0.01].map(|shift| {
        let viewpoint = Viewpoint {
            position: DVec3::new(shift / 32.0, 0.0, 0.0),
            ..Viewpoint::default()
        };
        render_without_ui(
            &mut renderer,
            stores.data(filling([64; 2]), viewpoint, &draws),
        );
        let frame = frame_pixels(&mut renderer);
        let left = pixel_at(&frame, 64, [31, 32]);
        let right = pixel_at(&frame, 64, [32, 32]);
        let green = decoded(left[1]) + decoded(right[1]);
        assert!((green - 0.5).abs() < 0.02, "the pair shows {green} green");
        right[0]
    });
    shut_down(renderer);
    assert!(
        before > 80 && before.abs_diff(after) <= 8,
        "red flashed from {before} to {after}"
    );
}

/// A drawn pixel spans one whole stripe pair: a tile's at half scale, and a sprite's at half size.
/// A one-texel pan must preserve their mean. The red cell beside them on the sheet must never enter
/// the filter.
pub(crate) fn minified_cells_filter_the_drawn_pixel_inside_each() {
    let mut renderer = renderer(64, 64);
    let mut stores = Stores::default();
    let row: Vec<u8> = (0..136)
        .flat_map(|x: i32| {
            if x >= 68 {
                [255, 0, 0, 255]
            } else if (x - 2).clamp(0, 63) % 4 < 2 {
                [0, 0, 0, 255]
            } else {
                [255; 4]
            }
        })
        .collect();
    let sheet = stores
        .textures
        .add("stripes", [136, 68], row.repeat(68), Mipmaps::AlphaWeighted)
        .expect("a sheet");
    let mut draws = Draws::default();
    let sprite = Sprite {
        texture: Some(sheet),
        rect: [2.0, 66.0].map(|at| Vec2::splat(at) / Vec2::new(136.0, 68.0)),
        ..Sprite::default()
    };
    draws.fill_tiles(2, |mut slots| {
        // An object over a tile still filters its own stripes.
        slots.set(0, Mat4::IDENTITY, &Sprite::default(), 1);
        slots.set(1, Mat4::IDENTITY, &sprite, 2);
    });
    let mut halved = Draws::default();
    let half = Mat4::from_scale(Vec3::new(0.5, 0.5, 1.0));
    halved.extend_sprites(std::iter::once((half, sprite, 2)));
    let viewport = filling([64; 2]);
    for (draws, render_scale, texel, inner) in [
        (&draws, 0.5, 1.0 / 64.0, 22..42),
        (&halved, 1.0, 1.0 / 128.0, 26..38),
    ] {
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            Viewpoint::default(),
            draws,
        );
        for pan in [0.0, 1.0, 2.0] {
            let viewpoint = Viewpoint {
                position: DVec3::new(pan * texel, 0.0, 0.0),
                ..Viewpoint::default()
            };
            let data = RenderData {
                render_scale,
                clear_color: [0.0, 0.0, 0.0, 1.0],
                ..stores.data(viewport, viewpoint, draws)
            };
            render_without_ui(&mut renderer, data);
            let frame = frame_pixels(&mut renderer);
            for x in 14..52 {
                let [r, g, b, _] = pixel_at(&frame, 64, [x, 32]);
                assert_eq!([r, g], [g, b], "red from the next cell at {x}");
                if inner.contains(&x) {
                    assert!(
                        r.abs_diff(188) <= 3,
                        "at scale {render_scale}, stripes averaged to {r} at {x}"
                    );
                }
            }
        }
    }
    shut_down(renderer);
}

/// Cut sprites draw opaque, writing depth, cut out below their cutoffs, and snapped sprites stand
/// on their texels.
///
/// - Two cut sprites crossing, each turned 30° about Y, each show where they're nearer, drawn in
///   either order. Blending, the later covers the earlier.
/// - A cut sprite's texels at or past its cutoff show whole, and those below it show nothing.
/// - A snapped sprite 0.3 of a texel off draws as one on its texels. Unsnapped, it doesn't.
pub(crate) fn cut_sprites_write_depth_and_cut_out() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 80;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 20 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -2.0,
            far: 2.0,
        },
        ..Viewpoint::default()
    };
    // Alphas of 1, 0.2, 0.8 and 0, white.
    let alphas: Vec<u8> = [255, 51, 204, 0]
        .into_iter()
        .flat_map(|alpha| [255, 255, 255, alpha])
        .collect();
    let alphas = stores
        .textures
        .add("alphas", [4, 1], &alphas, Mipmaps::None);
    let alphas = alphas.expect("a texture");
    // A checker of 4 by 4 texels.
    let checker: Vec<u8> = (0..16)
        .flat_map(|i| match (i % 4 + i / 4) % 2 {
            0 => [255, 255, 255, 255],
            _ => [40, 40, 40, 255],
        })
        .collect();
    let checker = stores
        .textures
        .add("checker", [4, 4], &checker, Mipmaps::None);
    let checker = checker.expect("a texture");
    let crossing = |turn: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(2.0, 1.6, 1.0),
            Quat::from_rotation_y(turn),
            Vec3::new(-2.0, 1.0, 0.0),
        )
    };
    let tinted = |r, g| Sprite {
        color: Vec4::new(r, g, 0.0, 1.0),
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    // Red's left is nearer, green's right.
    let red = (crossing(FRAC_PI_6), tinted(1.0, 0.0), 0);
    let green = (crossing(-FRAC_PI_6), tinted(0.0, 1.0), 0);
    let cut_out = Sprite {
        color: Vec4::new(0.0, 0.0, 1.0, 1.0),
        texture: Some(alphas),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let strip = Mat4::from_scale_rotation_translation(
        Vec3::new(2.0, 1.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(-2.0, -1.0, 0.0),
    );
    let snapped = Sprite {
        texture: Some(checker),
        sampler: Sampler::NearestClamp,
        snap: true,
        ..Sprite::default()
    };
    // Half a unit a texel.
    let checkered = |x: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(2.0, 2.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(x, 0.0, 0.0),
        )
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let mut drawn = |stores: &mut Stores, draws: &Draws| {
        settle(&mut renderer, stores, viewport, viewpoint, draws);
        frame_pixels(&mut renderer)
    };
    let mut frames = Vec::new();
    for (first, second) in [(red, green), (green, red)] {
        let mut draws = Draws::default();
        let sprites = [first, second, (strip, cut_out, 0)];
        let sprites = sprites.map(|(at, sprite, id)| (at, sprite, id, None));
        draws.extend_cut_sprites(&mut stores.shaders, sprites.into_iter());
        draws.push_sprite(checkered(2.15), snapped);
        frames.push(drawn(&mut stores, &draws));
    }
    let mut blended = Draws::default();
    blended.push_sprite(red.0, red.1);
    blended.push_sprite(green.0, green.1);
    let blended = drawn(&mut stores, &blended);
    let mut on_texels = Draws::default();
    on_texels.push_sprite(checkered(2.0), snapped);
    let on_texels = drawn(&mut stores, &on_texels);
    let mut unsnapped = Draws::default();
    unsnapped.push_sprite(
        checkered(2.15),
        Sprite {
            snap: false,
            ..snapped
        },
    );
    let unsnapped = drawn(&mut stores, &unsnapped);
    shut_down(renderer);
    let at = |pixels: &[u8], x: f32, y: f32| {
        pixel_at(
            pixels,
            WIDTH,
            [(80.0 + 20.0 * x) as u32, (40.0 - 20.0 * y) as u32],
        )
    };
    let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
    for frame in &frames {
        assert!(
            close(at(frame, -2.5, 1.0), red),
            "{:?}",
            at(frame, -2.5, 1.0)
        );
        assert!(
            close(at(frame, -1.5, 1.0), green),
            "{:?}",
            at(frame, -1.5, 1.0)
        );
        let blue = [0, 0, 255, 255];
        for (x, shown) in [(-2.75, true), (-2.25, false), (-1.75, true), (-1.25, false)] {
            let expected = if shown { blue } else { CLEARED };
            let found = at(frame, x, -1.0);
            assert!(
                close(found, expected),
                "at {x}: {found:?}, not {expected:?}"
            );
        }
    }
    assert!(frames[0] == frames[1], "the cut sprites' order shows");
    assert!(
        close(at(&blended, -2.5, 1.0), green),
        "{:?}",
        at(&blended, -2.5, 1.0)
    );
    let checkers = |pixels: &[u8]| region(pixels, WIDTH, [100, 0], [60, HEIGHT]);
    assert!(
        checkers(&frames[0]) == checkers(&on_texels),
        "the snapped sprite is off its texels"
    );
    assert!(
        checkers(&unsnapped) != checkers(&on_texels),
        "the unsnapped sprite is on its texels"
    );
    compare("cut_sprites", WIDTH, HEIGHT, &frames[0]);
}

/// Sprites lit at their corners blend the light smoothly across them, as tiles a light lit.
///
/// - Two white squares side by side, sharing the light along their shared edge, show no seam.
/// - A square lit alike at every corner shows that light, to within its packing.
/// - Gray light stays gray.
/// - A [lit](Sprite::lit) sprite without maps blends its corners' light too. One with a map takes
///   their mean, which `sprite.rs`'s own test checks.
pub(crate) fn sprites_lit_at_their_corners_blend_smoothly() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 80;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 20 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |[x, y]: [f32; 2], size: f32| {
        Mat4::from_translation(Vec3::new(x, y, 0.0)) * Mat4::from_scale(Vec3::new(size, size, 1.0))
    };
    let white = Sprite::default();
    let (dark, warm) = (Vec3::ZERO, Vec3::new(1.0, 0.6, 0.2));
    let (blue, bright) = (Vec3::new(0.2, 0.2, 1.0), Vec3::ONE);
    let quarter = Vec3::splat(0.25);
    // Corners bottom left, bottom right, top right, top left.
    let sprites = [
        // From x -3.5 to -1.5, dark to warm; then on to x 0.5, warm to blue below and white above.
        (place([-2.5, 0.0], 2.0), white, [dark, warm, warm, dark], 1),
        (
            place([-0.5, 0.0], 2.0),
            white,
            [warm, blue, bright, warm],
            2,
        ),
        (place([2.5, 1.0], 1.5), white, [quarter; 4], 3),
        (
            place([2.5, -1.0], 1.5),
            Sprite { lit: true, ..white },
            [dark, bright, bright, dark],
            4,
        ),
    ];
    let mut draws = Draws::default();
    draws.extend_shaded_sprites(sprites.into_iter());
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let pixels = renderer
        .read_back()
        .expect("the frame's pixels")
        .expect("a headless renderer's frame can be read back");
    // Pixel x 80 + 20 * x, y 40 - 20 * y.
    let at = |x: f32, y: f32| {
        let pixel = [(80.0 + 20.0 * x) as u32, (40.0 - 20.0 * y) as u32];
        pixel_at(&pixels, WIDTH, pixel)
    };
    // Across the shared edge, between pixel columns 49 and 50, the light steps no more than it
    // does between the columns either side.
    let step = |a: [u8; 4], b: [u8; 4]| (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
    for row in [22, 30, 40, 50, 58] {
        let [far_left, left, right, far_right] =
            [48, 49, 50, 51].map(|column| pixel_at(&pixels, WIDTH, [column, row]));
        let inside = step(far_left, left).max(step(right, far_right));
        let across = step(left, right);
        assert!(
            across <= inside + 2,
            "a seam at row {row}: {left:?} {right:?}"
        );
    }
    let warm_edge = at(-1.55, 0.0);
    assert!(
        warm_edge[0] > warm_edge[1] && warm_edge[1] > warm_edge[2],
        "{warm_edge:?}"
    );
    let even = at(2.5, 1.0);
    let expected = encoded(0.25);
    let within = even[..3]
        .iter()
        .all(|&channel| channel.abs_diff(expected) <= 2);
    assert!(within, "a quarter's light: {even:?} against {expected}");
    // From x 1.75 to 3.25, dark to bright.
    let lit = [2.0, 2.5, 3.0].map(|x| at(x, -1.0)[0]);
    let half = encoded(0.5);
    assert!(lit[1].abs_diff(half) <= 2, "{lit:?} against {half}");
    assert!(lit[0] + 40 < lit[1] && lit[1] + 20 < lit[2], "{lit:?}");
    for column in 116..144 {
        let [r, g, b, _] = pixel_at(&pixels, WIDTH, [column, 60]);
        let cast = r.abs_diff(g).max(g.abs_diff(b));
        assert!(cast <= 1, "gray light shows {:?} at {column}", [r, g, b]);
    }
    check(renderer, "corner_lit_sprites", WIDTH, HEIGHT);
}

/// Circles against their reference.
///
/// - a disc;
/// - a ring a fifth of its radius thick;
/// - a disc faded over half its radius;
/// - an ellipse;
/// - a half transparent disc over a sprite's corner;
/// - discs 8 and 3 pixels across, just as smooth.
///
/// Drawing the whole quad, or dropping alpha, changes hundreds of pixels.
pub(crate) fn circles_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let colored = |color: [f32; 4]| Circle {
        color: Vec4::from(color),
        ..Circle::default()
    };
    let mut draws = Draws::default();
    // First, under the purple disc.
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    draws.push_sprite(place([0.25, -1.25], [1.0, 1.0]), orange);
    let ring = Circle {
        thickness: 0.2,
        ..colored([0.9, 0.5, 0.1, 1.0])
    };
    let faded = Circle {
        fade: 0.5,
        ..colored([0.1, 0.8, 0.9, 1.0])
    };
    for (at, size, circle) in [
        ([-2.0, 1.0], [1.5, 1.5], Circle::default()),
        ([0.0, 1.0], [1.5, 1.5], ring),
        ([2.0, 1.0], [1.5, 1.5], faded),
        ([-1.75, -1.0], [2.2, 1.2], colored([0.2, 0.8, 0.3, 1.0])),
        ([0.75, -0.75], [1.2, 1.2], colored([0.6, 0.2, 0.9, 0.5])),
        ([2.0, -1.0], [0.2, 0.2], Circle::default()),
        ([2.5, -1.0], [0.075, 0.075], Circle::default()),
    ] {
        draws.push_circle(&mut stores.shaders, place(at, size), circle);
    }
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "circles", WIDTH, HEIGHT);
}

/// Small shapes shine alike wherever they fall between pixels, and by their area however small.
///
/// White on black, at 16 places a quarter of a pixel apart: discs 3 and 0.8 pixels across, a ring a
/// tenth of a pixel thick, a disc seen 85 degrees from facing the view, and a panel 2.6 pixels
/// across, square on and turned. A quad cut off at its shape's edge draws the first a fifth short
/// in its worst place here.
///
/// Then, from an eye looking level, a ring round its feet, whose middle shows no size, and a disc 10
/// m ahead just under the eye, which mustn't stretch across the view for being drawn a pixel thick.
pub(crate) fn small_shapes_keep_their_light_as_they_move() {
    const CELL: u32 = 12;
    const PLACES: u32 = 16;
    const SHAPES: usize = 6;
    const SIZE: [u32; 2] = [CELL * PLACES, CELL * SHAPES as u32];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    // A pixel a unit, from the bottom left.
    let viewpoint = Viewpoint {
        position: DVec3::new(f64::from(SIZE[0]) / 2.0, f64::from(SIZE[1]) / 2.0, 0.0),
        projection: Projection::Orthographic {
            height: SIZE[1] as f32,
            near: -10.0,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let ring = Circle {
        thickness: 0.1 / 3.0,
        ..Circle::default()
    };
    let panel = Panel::plain(Vec2::splat(2.6), Vec4::ONE);
    let tilt = math::to_radians(85.0);
    // Each with its area in pixels, and how much of that its light may be off by.
    let shapes: [(Mat4, Option<Circle>, f32, f32); SHAPES] = [
        (
            Mat4::from_scale(Vec3::splat(3.0)),
            Some(Circle::default()),
            PI * 2.25,
            0.08,
        ),
        (
            Mat4::from_scale(Vec3::splat(0.8)),
            Some(Circle::default()),
            PI * 0.16,
            0.3,
        ),
        (
            Mat4::from_scale(Vec3::splat(6.0)),
            Some(ring),
            PI * 0.6,
            0.16,
        ),
        (
            Mat4::from_rotation_x(tilt) * Mat4::from_scale(Vec3::splat(6.0)),
            Some(Circle::default()),
            PI * 9.0 * math::libm::cosf(tilt),
            0.3,
        ),
        (Mat4::IDENTITY, None, 6.76, 0.12),
        (Mat4::from_rotation_z(0.5), None, 6.76, 0.14),
    ];
    let mut draws = Draws::default();
    for (row, (shape, circle, ..)) in shapes.iter().enumerate() {
        for i in 0..PLACES {
            let middle = CELL as f32 / 2.0;
            let x = (i * CELL) as f32 + middle + (i % 4) as f32 / 4.0;
            let y = (row as u32 * CELL) as f32 + middle + (i / 4) as f32 / 4.0;
            let at = Mat4::from_translation(Vec3::new(x, y, 0.0)) * *shape;
            match circle {
                Some(circle) => draws.push_circle(&mut stores.shaders, at, *circle),
                None => draws.push_panel(&mut stores.shaders, at, &panel),
            }
        }
    }
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        clear_color: [0.0, 0.0, 0.0, 1.0],
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    let shown = std::array::from_fn::<[f32; 2], SHAPES, _>(|row| {
        let light = (0..PLACES).map(|i| {
            let top = SIZE[1] - (row as u32 + 1) * CELL;
            let pixels = (0..CELL * CELL).map(|p| [i * CELL + p % CELL, top + p / CELL]);
            let light = pixels.map(|at| decoded(pixel_at(&frame, SIZE[0], at)[0]));
            light.sum::<f32>() / shapes[row].2
        });
        light.fold([f32::MAX, 0.0], |[least, most], light| {
            [least.min(light), most.max(light)]
        })
    });
    for ([least, most], (.., off)) in shown.into_iter().zip(shapes) {
        assert!(
            least >= 1.0 - off && most <= 1.0 + off,
            "the least and most of its light each shape shows: {shown:?}"
        );
    }
    let level = Viewpoint {
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let lying = |down: f32, ahead: f32, across: f32| {
        Mat4::from_translation(Vec3::new(0.0, -down, -ahead))
            * Mat4::from_rotation_x(-FRAC_PI_2)
            * Mat4::from_scale(Vec3::splat(across))
    };
    let round = Circle {
        thickness: 0.1,
        ..Circle::default()
    };
    draws.clear();
    draws.push_circle(&mut stores.shaders, lying(1.7, 0.0, 10.0), round);
    draws.push_circle(
        &mut stores.shaders,
        lying(0.05, 10.0, 6.0),
        Circle::default(),
    );
    let data = RenderData {
        clear_color: [0.0, 0.0, 0.0, 1.0],
        ..stores.data(viewport, level, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    let light = |rows: std::ops::Range<u32>| {
        let pixels = rows.flat_map(|y| (0..SIZE[0]).map(move |x| [x, y]));
        let light = pixels.map(|at| decoded(pixel_at(&frame, SIZE[0], at)[0]));
        light.sum::<f32>()
    };
    let (disc, ring) = (light(0..45), light(45..SIZE[1]));
    assert!(disc < 30.0, "a disc of 6 pixels' light shows {disc}");
    assert!((ring / 453.6 - 1.0).abs() < 0.03, "the ring shows {ring}");
    shut_down(renderer);
}

/// Panels against their reference.
///
/// - a rounded panel with a border;
/// - a shade from opaque to clear across, over a sprite;
/// - a soft glow;
/// - a panel half revealed from the left;
/// - a panel with a band of light across it;
/// - a pill, its radius past half its height, and a border thinner than a pixel.
///
/// Dropping the rounding, the easing or the softness changes hundreds of pixels.
pub(crate) fn panels_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A pixel a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let blue = Vec4::new(0.05, 0.2, 0.8, 1.0);
    let orange = Vec4::new(0.9, 0.35, 0.05, 1.0);
    let size = Vec2::new(64.0, 56.0);
    let under = Sprite {
        color: orange,
        ..Sprite::default()
    };
    let mut draws = Draws::default();
    let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    draws.push_sprite(
        at(0.0, 40.0) * Mat4::from_scale(Vec3::new(64.0, 24.0, 1.0)),
        under,
    );
    let bordered = Panel {
        radius: 14.0,
        border: 4.0,
        border_color: Vec4::ONE,
        ..Panel::plain(size, blue)
    };
    let glow = Panel {
        softness: 28.0,
        ..Panel::plain(size, orange)
    };
    let revealed = Panel {
        reveal: 0.5,
        ..Panel::down(size, Vec4::ONE, blue)
    };
    let shining = Panel {
        shine: Vec2::new(0.5, 0.2),
        shine_color: Vec4::new(0.8, 0.8, 0.8, 0.0),
        ..Panel::plain(size, blue)
    };
    let pill = Panel {
        radius: 100.0,
        border: 0.5,
        border_color: Vec4::ONE,
        ..Panel::plain(Vec2::new(64.0, 24.0), blue * 0.5)
    };
    for (x, y, panel) in [
        (-78.0, 40.0, bordered),
        (0.0, 40.0, Panel::across(size, blue, blue.with_w(0.0))),
        (78.0, 40.0, glow),
        (-78.0, -40.0, revealed),
        (0.0, -40.0, shining),
        (78.0, -40.0, pill),
    ] {
        draws.push_panel(&mut stores.shaders, at(x, y), &panel);
    }
    let view = filling([WIDTH, HEIGHT]);
    // More frames than are in flight.
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(view, viewpoint, &draws));
    }
    settle(&mut renderer, &mut stores, view, viewpoint, &draws);
    check(renderer, "panels", WIDTH, HEIGHT);
}

/// A panel shows only where its mask has alpha. Until the mask has streamed nothing shows, not the
/// whole panel through the white pixel that stands in for a texture.
pub(crate) fn a_panel_shows_through_its_mask_once_that_has_streamed() {
    const SIDE: u32 = 32;
    let mut renderer = renderer(SIDE, SIDE);
    let mut stores = Stores::default();
    let mask = (stores.textures)
        .reserve("mask", [4, 4], Mipmaps::AlphaWeighted)
        .expect("a texture");
    let panel = Panel {
        mask: Some(mask),
        ..Panel::plain(Vec2::splat(32.0), Vec4::ONE)
    };
    let mut draws = Draws::default();
    draws.push_panel(&mut stores.shaders, Mat4::IDENTITY, &panel);
    let (view, viewpoint) = (filling([SIDE; 2]), pixel_viewpoint(SIDE));
    // The middles of its left half and its right one.
    let mut halves = |stores: &mut Stores| {
        settle(&mut renderer, stores, view, viewpoint, &draws);
        // What was streamed last shows in the frame after.
        render_without_ui(&mut renderer, stores.data(view, viewpoint, &draws));
        let frame = frame_pixels(&mut renderer);
        [[6, 16], [26, 16]].map(|at| pixel_at(&frame, SIDE, at))
    };
    let waits = halves(&mut stores);
    // Its left half covers, and its right doesn't.
    let pixels = [
        [255, 255, 255, 255],
        [255; 4],
        [255, 255, 255, 0],
        [255, 255, 255, 0],
    ];
    let pixels: Vec<u8> = pixels.concat().repeat(4);
    (stores.textures).fill(mask, pixels).expect("its pixels");
    let shows = halves(&mut stores);
    shut_down(renderer);
    for pixel in waits {
        assert!(close(pixel, CLEARED), "{pixel:?} before its mask came");
    }
    assert!(close(shows[0], [255; 4]), "{:?} where it covers", shows[0]);
    assert!(close(shows[1], CLEARED), "{:?} where it doesn't", shows[1]);
}

/// How far the distances of [`ring_and_square`]'s field reach, in its texels.
const FIELD_RANGE: f32 = 8.0;

/// A field of two cells, a ring then a square, as a page of glyphs holds them.
fn ring_and_square(stores: &mut Stores) -> Texture {
    /// Each cell's texels across and down.
    const CELL: u32 = 32;
    // Signed distances inward from the edges, in texels, at each texel's middle.
    let ring = |x: f32, y: f32| {
        let from = Vec2::new(x, y).length();
        (12.0 - from).min(from - 6.0)
    };
    let square = |x: f32, y: f32| {
        let outside = Vec2::new(x.abs() - 11.0, y.abs() - 11.0);
        let past = outside.max(Vec2::ZERO).length();
        if past > 0.0 {
            -past
        } else {
            -outside.max_element()
        }
    };
    let mut pixels = Vec::with_capacity((CELL * 2 * CELL * 4) as usize);
    for y in 0..CELL {
        for cell in [&ring as &dyn Fn(f32, f32) -> f32, &square] {
            for x in 0..CELL {
                let middle = CELL as f32 / 2.0;
                let distance = cell(x as f32 + 0.5 - middle, y as f32 + 0.5 - middle);
                let byte = ((distance / FIELD_RANGE + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                pixels.extend_from_slice(&[byte; 4]);
            }
        }
    }
    let field = (stores.textures).add("field", [CELL * 2, CELL], pixels, Texels::Data);
    field.expect("a field")
}

/// Cell `cell` of [`ring_and_square`]'s `field`: 0 for the ring, 1 for the square.
fn glyph_of(field: Texture, cell: f32, color: Vec4) -> Glyph {
    Glyph {
        color,
        field,
        rect: [Vec2::new(cell / 2.0, 0.0), Vec2::new(cell / 2.0 + 0.5, 1.0)],
        range: FIELD_RANGE,
        grow: 0.0,
        softness: 0.0,
        under: None,
    }
}

/// Glyphs of a ring and a square against their reference.
///
/// This test computes the glyphs' distance field.
///
/// - Rings are 8 to 120 pixels across, from a quarter of a pixel a texel to nearly four. Each is
///   smoothed over a pixel.
/// - Squares keep square corners: one plain, one turned, one half transparent and one small.
/// - A black ring on white is about as heavy to the eye as a white one on black. Blending light
///   makes the white one 1.27 times as heavy, and thinner strokes more.
///
/// Drawing the whole quad would change hundreds of pixels.
pub(crate) fn text_matches_its_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let field = ring_and_square(&mut stores);
    let glyph = |cell, color: [f32; 4]| glyph_of(field, cell, Vec4::from(color));
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |[x, y]: [f32; 2], size: f32, angle: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(size, size, 1.0),
            Quat::from_rotation_z(angle),
            Vec3::new(x, y, 0.0),
        )
    };
    let mut draws = Draws::default();
    // First, under the half transparent square.
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    draws.push_sprite(place([1.25, -1.25], 1.0, 0.0), orange);
    draws.push_sprite(place([3.4, 1.3], 1.0, 0.0), Sprite::default());
    let black = Sprite {
        color: Vec4::W,
        ..Sprite::default()
    };
    draws.push_sprite(place([3.4, 0.3], 1.0, 0.0), black);
    let white = [1.0; 4];
    let rings = [
        (-3.4, 0.2),
        (-3.0, 0.4),
        (-2.4, 0.8),
        (-1.2, 1.6),
        (1.2, 3.0),
    ];
    let mut glyphs: Vec<(Mat4, Glyph, u64)> = (rings.iter())
        .map(|&(x, size)| (place([x, 1.0], size, 0.0), glyph(0.0, white), 0))
        .collect();
    glyphs.extend(
        [
            (
                place([-3.0, -1.0], 1.2, 0.0),
                glyph(1.0, [0.2, 0.8, 0.3, 1.0]),
            ),
            (
                place([-1.25, -1.0], 1.2, 0.5),
                glyph(1.0, [0.1, 0.8, 0.9, 1.0]),
            ),
            (
                place([0.75, -0.75], 1.2, 0.0),
                glyph(1.0, [0.6, 0.2, 0.9, 0.5]),
            ),
            (place([3.0, -1.0], 0.6, 0.0), glyph(1.0, white)),
            (
                place([3.4, 1.3], 0.4, 0.0),
                glyph(0.0, [0.0, 0.0, 0.0, 1.0]),
            ),
            (place([3.4, 0.3], 0.4, 0.0), glyph(0.0, white)),
        ]
        .map(|(at, glyph)| (at, glyph, 0)),
    );
    draws.extend_glyphs(&mut stores.shaders, glyphs.into_iter());
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let frame = frame_pixels(&mut renderer);
    // How far the levels about a ring's middle are from `ground`, in whole steps from it.
    let ink = |middle: [u32; 2], ground: u8| {
        let pixels = (0..400).map(|p| [middle[0] - 10 + p % 20, middle[1] - 10 + p / 20]);
        let steps = pixels.map(|at| pixel_at(&frame, WIDTH, at)[0].abs_diff(ground));
        steps.map(f32::from).sum::<f32>() / 255.0
    };
    let (dark, light) = (ink([296, 28], 255), ink([296, 68], 0));
    assert!(
        (0.95..1.15).contains(&(light / dark)),
        "white on black shows {light} pixels, black on white {dark}"
    );
    check(renderer, "text", WIDTH, HEIGHT);
}

/// Outlines, shadows and glows under glyphs, against their reference.
///
/// Along the top, over an orange bar:
///
/// - a ring and a square, each outlined, the square's outline round at its corners;
/// - the two half transparent, whose outlines must not show through them;
/// - an outline alone, its square left out.
///
/// Along the bottom: a soft shadow set off from its square, a glow round a ring, an outline and a
/// glow that ask for more than the field reaches, and a small outlined ring.
///
/// Drawing the half transparent square's outline whole changes over 1,000 pixels.
pub(crate) fn text_effects_match_their_reference() {
    const WIDTH: u32 = 400;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let field = ring_and_square(&mut stores);
    // A pixel a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32, y: f32, size: f32| {
        Mat4::from_translation(Vec3::new(x, y, 0.0)) * Mat4::from_scale(Vec3::new(size, size, 1.0))
    };
    let mut draws = Draws::default();
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    let bar = Mat4::from_scale(Vec3::new(380.0, 24.0, 1.0));
    draws.push_sprite(
        Mat4::from_translation(Vec3::new(0.0, 40.0, 0.0)) * bar,
        orange,
    );
    let blue = Vec4::new(0.05, 0.2, 0.8, 1.0);
    let plain = |cell, color| glyph_of(field, cell, color);
    let outline = |cell, grow, color: Vec4, under| Glyph {
        grow,
        under: Some(Vec4::ONE.with_w(under)),
        ..glyph_of(field, cell, color)
    };
    let soft = |cell, grow, softness, color| Glyph {
        grow,
        softness,
        ..glyph_of(field, cell, color)
    };
    let half = Vec4::new(1.0, 1.0, 1.0, 0.5);
    let glyphs = [
        (at(-160.0, 40.0, 72.0), outline(0.0, 2.0, blue, 1.0)),
        (at(-160.0, 40.0, 72.0), plain(0.0, Vec4::ONE)),
        (at(-80.0, 40.0, 72.0), outline(1.0, 2.0, blue, 1.0)),
        (at(-80.0, 40.0, 72.0), plain(1.0, Vec4::ONE)),
        (
            at(0.0, 40.0, 72.0),
            outline(0.0, 2.0, blue.with_w(0.5), 0.5),
        ),
        (at(0.0, 40.0, 72.0), plain(0.0, half)),
        (
            at(80.0, 40.0, 72.0),
            outline(1.0, 2.0, blue.with_w(0.5), 0.5),
        ),
        (at(80.0, 40.0, 72.0), plain(1.0, half)),
        (at(160.0, 40.0, 72.0), outline(1.0, 2.0, Vec4::ONE, 0.0)),
        (at(-156.0, -44.0, 72.0), soft(1.0, 0.0, 3.0, blue)),
        (at(-160.0, -40.0, 72.0), plain(1.0, Vec4::ONE)),
        (at(-80.0, -40.0, 72.0), soft(0.0, 1.0, 3.0, orange.color)),
        (at(-80.0, -40.0, 72.0), plain(0.0, Vec4::ONE)),
        (at(0.0, -40.0, 72.0), outline(1.0, 100.0, blue, 1.0)),
        (at(0.0, -40.0, 72.0), plain(1.0, Vec4::ONE)),
        (at(80.0, -40.0, 72.0), soft(0.0, 0.0, 100.0, orange.color)),
        (at(150.0, -40.0, 16.0), outline(0.0, 2.0, blue, 1.0)),
        (at(150.0, -40.0, 16.0), plain(0.0, Vec4::ONE)),
    ];
    let glyphs = glyphs.map(|(at, glyph)| (at, glyph, 0));
    draws.extend_glyphs(&mut stores.shaders, glyphs.into_iter());
    let view = filling([WIDTH, HEIGHT]);
    // More frames than are in flight.
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(view, viewpoint, &draws));
    }
    settle(&mut renderer, &mut stores, view, viewpoint, &draws);
    check(renderer, "text_effects", WIDTH, HEIGHT);
}

/// A view's canvas over its world, against its reference.
///
/// The canvas holds squares in its corners, a half transparent bar and a disc. The world holds a
/// near opaque square and a nearer sprite. A canvas drawn at the far plane, under the square, makes
/// 3,360 pixels differ.
pub(crate) fn the_canvas_matches_its_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = Viewport {
        origin: [40, 20],
        size: [160, 120],
    };
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    // 0.7 ahead, where the view is about 0.81 by 1.08: all but its right edge.
    let near = Mat4::from_scale_rotation_translation(
        Vec3::new(1.0, 0.85, 1.0),
        Quat::IDENTITY,
        Vec3::new(-0.1, 0.0, 3.3),
    );
    draws.push(square, flat, near, Vec4::new(0.4, 0.4, 0.4, 1.0));
    let cyan = Sprite {
        color: Vec4::new(0.1, 0.8, 0.9, 1.0),
        ..Sprite::default()
    };
    // 0.55 ahead, about 15 pixels across.
    let in_front = Mat4::from_scale_rotation_translation(
        Vec3::new(0.08, 0.08, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.04, 0.0, 3.45),
    );
    draws.push_sprite(in_front, cyan);
    // In pixels from the view's bottom left.
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let colored = |color: [f32; 4]| Sprite {
        color: Vec4::from(color),
        ..Sprite::default()
    };
    let mut canvas = Draws::default();
    for (at, color) in [
        ([8.0, 8.0], [0.9, 0.1, 0.1, 1.0]),
        ([152.0, 8.0], [0.1, 0.8, 0.2, 1.0]),
        ([8.0, 112.0], [0.1, 0.2, 0.9, 1.0]),
        ([152.0, 112.0], [0.9, 0.8, 0.1, 1.0]),
    ] {
        canvas.push_sprite(place(at, [16.0, 16.0]), colored(color));
    }
    canvas.push_sprite(
        place([80.0, 60.0], [120.0, 20.0]),
        colored([1.0, 1.0, 1.0, 0.5]),
    );
    let orange = Circle {
        color: Vec4::new(0.9, 0.5, 0.1, 1.0),
        ..Circle::default()
    };
    canvas.push_circle(
        &mut stores.shaders,
        place([40.0, 90.0], [24.0, 24.0]),
        orange,
    );
    // More frames than are in flight, and until everything is drawable.
    for _ in 0..200 {
        let data = RenderData {
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if renderer.streaming().is_empty() {
            break;
        }
    }
    assert!(renderer.streaming().is_empty());
    check(renderer, "canvas", WIDTH, HEIGHT);
}

/// The canvas shows its colors as given under every tonemapper, over a view the tonemapper maps.
///
/// White on the canvas shows as 255 and a 0.2 gray as 124, give or take the dither's step. The
/// world's white under it maps as the tonemapper says: ACES shows it at about 226. Half a canvas's
/// white lays half over the view. The frame's output and the view read back agree, though only the
/// read back keeps the view's tonemapped image.
pub(crate) fn the_canvas_shows_its_colors_under_any_tonemapper() {
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 32;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint::default();
    let mut draws = Draws::default();
    draws.push_sprite(Mat4::from_scale(Vec3::splat(8.0)), Sprite::default());
    // In pixels from the view's bottom left.
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let colored = |color: [f32; 4]| Sprite {
        color: Vec4::from(color),
        ..Sprite::default()
    };
    let mut canvas = Draws::default();
    canvas.push_sprite(place([8.0, 16.0], [16.0, 32.0]), colored([1.0; 4]));
    canvas.push_sprite(
        place([24.0, 16.0], [16.0, 32.0]),
        colored([0.2, 0.2, 0.2, 1.0]),
    );
    canvas.push_sprite(
        place([40.0, 16.0], [16.0, 32.0]),
        colored([0.0, 0.0, 0.0, 0.5]),
    );
    let viewport = filling([WIDTH, HEIGHT]);
    let [white, gray, half, world] = [[8, 16], [24, 16], [40, 16], [56, 16]];
    // Until everything is drawable: the first frame draws no sprite whose texture still streams.
    for _ in 0..200 {
        let data = RenderData {
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if renderer.streaming().is_empty() {
            break;
        }
    }
    assert!(renderer.streaming().is_empty());
    for tonemapper in Tonemapper::ALL {
        for read_view in [false, true] {
            let data = RenderData {
                tonemapper,
                read_view,
                canvas: &canvas,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            let frame = frame_pixels(&mut renderer);
            let at = |pixel| pixel_at(&frame, WIDTH, pixel);
            assert_eq!(at(white), [255; 4], "{tonemapper:?}'s canvas white");
            let got = at(gray);
            assert!(
                close(got, [124, 124, 124, 255]),
                "{tonemapper:?}'s canvas gray is {got:?}"
            );
            // Half black over the view halves its linear light.
            let shown = at(world);
            let halved = |channel: u8| encoded(0.5 * decoded(channel));
            let [r, ..] = at(half);
            assert!(
                r.abs_diff(halved(shown[0])) <= 2,
                "{tonemapper:?} shows {r} under half black, over {shown:?}"
            );
            if tonemapper == Tonemapper::Aces {
                assert!(
                    (220..=232).contains(&shown[0]),
                    "ACES maps the world's white to {shown:?}"
                );
            }
            let read = view_read(&renderer);
            assert_eq!(read, read_view.then_some(([WIDTH, HEIGHT], frame)));
        }
    }
    shut_down(renderer);
}

/// Outlines of IDs 3 and 7, 3 pixels wide, against their reference.
///
/// - An outline goes round a disc and a square of 7.
/// - One shape's outline goes round 7's corner and a square of 3 over it.
/// - An outline stops at the view's edge.
/// - No outline goes round squares of no entity and of 5.
///
/// The band and glow are read off the disc's row.
///
/// - Outlines of no IDs, or 0, NaN and negative widths, change no pixel.
/// - Picks are read back first, so the outline's ID reads wait for a copy too.
/// - The view read back shows the outline as the frame does.
pub(crate) fn outlines_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let colored = |[r, g, b]: [f32; 3]| Sprite {
        color: Vec4::new(r, g, b, 1.0),
        ..Sprite::default()
    };
    let mut draws = Draws::default();
    let disc = Circle {
        color: Vec4::new(0.2, 0.6, 0.9, 1.0),
        ..Circle::default()
    };
    // 60 pixels across, its middle at (60, 50).
    let disc = (place([-1.5, 0.75], [1.5, 1.5]), disc, 7);
    draws.extend_circles(&mut stores.shaders, [disc].into_iter());
    draws.extend_sprites(
        [
            // From (120, 110) to (180, 170), past the view's bottom.
            (place([0.75, -1.5], [1.5, 1.5]), colored([0.3, 0.7, 0.3]), 7),
            // From (160, 98) to (192, 130), over the square's corner.
            (place([1.4, -0.85], [0.8, 0.8]), colored([0.8, 0.3, 0.3]), 3),
            (
                place([-1.5, -1.25], [0.8, 0.8]),
                colored([0.6, 0.6, 0.6]),
                0,
            ),
            (place([2.3, 1.0], [0.8, 0.8]), colored([0.8, 0.8, 0.2]), 5),
        ]
        .into_iter(),
    );
    let orange = Vec4::new(1.0, 0.35, 0.02, 1.0);
    let outline = |ids, width| Outline {
        ids,
        color: orange,
        width,
    };
    // A frame without an outline, everything drawable.
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let mut plain = None;
    let nothing = [
        outline(&[], 3.0),
        outline(&[7], 0.0),
        outline(&[7], f32::NAN),
        outline(&[3, 7], -1.0),
    ];
    for outlined in [None].into_iter().chain(nothing.map(Some)) {
        let data = RenderData {
            outline: outlined,
            ..stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back");
        let Some(plain) = &plain else {
            plain = Some(pixels);
            continue;
        };
        let differing = (pixels.iter().zip(plain))
            .filter(|&(&a, &b)| a.abs_diff(b) > 1)
            .count();
        assert_eq!(differing, 0, "{outlined:?} outlined something");
    }
    // More frames than are in flight, each picking the disc's middle first.
    let picks = [PixelPick {
        tag: 1,
        pixel: [60, 50],
    }];
    for _ in 0..3 {
        let data = RenderData {
            picks: &picks,
            outline: Some(outline(&[3, 7], 3.0)),
            read_view: true,
            ..stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let read = view_read(&renderer);
    let pixels = frame_pixels(&mut renderer);
    assert_eq!(read, Some(([WIDTH, HEIGHT], pixels.clone())));
    // Left of the disc (first pixel x = 30) along its middle row, red blends as light from 39 to
    // 255 by alpha. The band is solid to 3 pixels and smoothed over the next. The glow follows:
    // half the band's alpha at its inner edge, falling by the square to 0 at twice the width.
    let (clear, orange_red) = (decoded(39), 1.0);
    for (away, alpha) in [
        (1, 1.0),
        (2, 1.0),
        (3, 1.0),
        (4, 0.5 * (2.0f32 / 3.0) * (2.0 / 3.0)),
        (5, 0.5 * (1.0f32 / 3.0) * (1.0 / 3.0)),
        (6, 0.0),
        (9, 0.0),
    ] {
        let red = f32::from(pixels[((50 * WIDTH + 30 - away) * 4) as usize]);
        let want = f32::from(encoded(clear + alpha * (orange_red - clear)));
        assert!(
            (red - want).abs() <= 2.0,
            "{away} pixels from the disc, red is {red}, not {want}"
        );
    }
    shut_down(renderer);
    compare("outlines", WIDTH, HEIGHT, &pixels);
}

/// An outline rings the whole shape of what it's of, whatever is in front.
///
/// What it's of is drawn each way a world draws: from the scene, as a frame's mesh, as a sprite and
/// as a kept sprite. The same pixels are the band's with a mesh, a sprite and the canvas over it as
/// with nothing there: each lies within the shape, or across its edge.
pub(crate) fn an_outline_rings_its_whole_shape_whatever_is_in_front() {
    const SIDE: u32 = 128;
    let mut renderer = renderer(SIDE, SIDE);
    let mut stores = Stores::default();
    // 32 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |x: f32, y: f32, z: f32, side: f32| {
        Mat4::from_translation(Vec3::new(x, y, z)) * Mat4::from_scale(Vec3::new(side, side, 1.0))
    };
    let square = square(&mut stores.meshes);
    let flat = flat_shader(&mut stores.shaders);
    let mesh = |color| MeshDraw::new(square, flat, color);
    let (green, gray) = (Vec4::new(0.1, 0.4, 0.1, 1.0), Vec4::new(0.3, 0.3, 0.3, 1.0));
    let sprite = |color| Sprite {
        color,
        ..Sprite::default()
    };
    let orange = Vec4::new(1.0, 0.35, 0.02, 1.0);
    let ground = place(0.0, 0.0, 0.0, 2.5);
    let pose = Pose {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::new(2.5, 2.5, 1.0),
    };
    let mut kept = KeptSprites::default();
    assert!(kept.set(3, KeptSprite::new(pose, pose, &sprite(green), 7)));
    stores.uploads.take_kept_sprites(&mut kept);

    // Which pixels are the band's, with the ground drawn as `drawn` says and `covered` or not.
    let mut band = |drawn: &str, covered: bool| {
        stores.scene.clear();
        let mut draws = Draws::default();
        let mut canvas = Draws::default();
        match drawn {
            "scene" => stores.scene.set(4, ground, &mesh(green), 7),
            "mesh" => draws.push_draw(ground, &mesh(green), 7),
            "sprite" => draws.extend_sprites([(ground, sprite(green), 7)].into_iter()),
            _ => draws.extend_kept_sprites(&mut stores.shaders, [3].into_iter()),
        }
        if covered {
            // Within the ground, then across its left edge.
            stores
                .scene
                .set(5, place(0.5, 0.5, 0.5, 0.6), &mesh(gray), 9);
            stores
                .scene
                .set(6, place(-1.25, 0.0, 0.5, 0.6), &mesh(gray), 9);
            let unit = (place(-0.4, -0.6, 0.6, 0.5), sprite(gray), 9);
            draws.extend_sprites([unit].into_iter());
            // From the view's top left, in its pixels: a label over the ground and its right edge.
            let label = Mat4::from_translation(Vec3::new(100.0, -90.0, 0.0))
                * Mat4::from_scale(Vec3::new(40.0, 6.0, 1.0));
            canvas.push_sprite(label, sprite(Vec4::ONE));
        }
        draws.draw_scene();
        stores.uploads.take_scene(&mut stores.scene);
        settle(
            &mut renderer,
            &mut stores,
            filling([SIDE; 2]),
            viewpoint,
            &draws,
        );
        let data = RenderData {
            outline: Some(Outline {
                ids: &[7],
                color: orange,
                width: 3.0,
            }),
            canvas: &canvas,
            ..stores.data(filling([SIDE; 2]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        let solid = [1.0, 0.35, 0.02].map(encoded);
        let solid = [solid[0], solid[1], solid[2], 255];
        let at = |i: u32| close(pixel_at(&pixels, SIDE, [i % SIDE, i / SIDE]), solid);
        (0..SIDE * SIDE).filter(|&i| at(i)).collect::<Vec<_>>()
    };
    for drawn in ["scene", "mesh", "sprite", "kept sprite"] {
        let alone = band(drawn, false);
        // 80 pixels a side, 3 wide, its corners rounded.
        assert!(
            (940..=4 * 3 * 80 + 4 * 9).contains(&alone.len()),
            "{drawn}: a band of {} pixels",
            alone.len()
        );
        let covered = band(drawn, true);
        let differing = (alone.iter().filter(|at| !covered.contains(at)))
            .chain(covered.iter().filter(|at| !alone.contains(at)));
        assert_eq!(
            differing.count(),
            0,
            "{drawn}: what's in front moved the band"
        );
    }
    shut_down(renderer);
}

/// Grids against their references, set up like the engine's grid sets them for its camera.
///
/// - On the ground in perspective: antialiased, each power of ten fading into the next, and all
///   fading toward the horizon.
/// - In XY, orthographic: crisp and a pixel wide, with the line at x = 10 brighter.
pub(crate) fn grids_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let red = Vec3::new(0.8, 0.1, 0.1);
    let green = Vec3::new(0.1, 0.7, 0.1);
    let blue = Vec3::new(0.1, 0.3, 0.9);
    // Showing the horizon; the square a thousand times the eye's height.
    let above = Viewpoint {
        position: DVec3::new(0.3, 2.0, 3.0),
        rotation: Quat::from_rotation_x(-PI / 8.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let around_foot = Mat4::from_cols(
        Vec4::new(2000.0, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 0.0, 2000.0, 0.0),
        Vec4::Y,
        Vec4::new(0.3, 0.0, 3.0, 1.0),
    );
    let ground = Grid {
        first: red,
        first_center: 0.3,
        second: blue,
        second_center: 3.0,
        eye: Vec3::new(0.0, 2.0, 0.0),
        coarsest: 3.0,
        normal: Vec3::Y,
        lines: GridLines::Perspective,
    };
    // 16 pixels a unit; the square twice the view's width.
    let facing = Viewpoint {
        position: DVec3::new(5.0, 1.5, 0.0),
        projection: Projection::Orthographic {
            height: 10.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let over_view = Mat4::from_cols(
        Vec4::new(30.0, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 10.0, 0.0, 0.0),
        Vec4::Z,
        Vec4::new(5.0, 1.5, 0.0, 1.0),
    );
    let upright = Grid {
        first: red,
        first_center: 5.0,
        second: green,
        second_center: 1.5,
        eye: Vec3::NEG_Z,
        coarsest: 3.0,
        normal: Vec3::Z,
        lines: GridLines::Crisp,
    };
    for (name, viewpoint, transform, grid) in [
        ("grid_perspective", above, around_foot, ground),
        ("grid_crisp", facing, over_view, upright),
    ] {
        let mut draws = Draws::default();
        draws.push_grid(&mut stores.meshes, &mut stores.shaders, transform, grid);
        // More frames than are in flight.
        for _ in 0..3 {
            let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
            render_without_ui(&mut renderer, data);
        }
        settle(
            &mut renderer,
            &mut stores,
            filling([WIDTH, HEIGHT]),
            viewpoint,
            &draws,
        );
        compare(name, WIDTH, HEIGHT, &frame_pixels(&mut renderer));
    }
    shut_down(renderer);
}

/// Lines in perspective against their reference.
///
/// - Lines 1, 2, 4 and 8 pixels wide, and one half a pixel wide, drawn a pixel wide at half
///   brightness.
/// - A turned square's outline, whose lines meet at its corners.
/// - A receding line, as wide all along.
/// - A line to behind the camera, cut at the near plane. Uncut, it would be mirrored through the
///   view's middle.
/// - A line behind an opaque square and one in front of it.
/// - A wide half transparent line over a sprite.
pub(crate) fn lines_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // At z = 0, 34.6 pixels a unit.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let mut line = |draws: &mut Draws,
                    transform: Mat4,
                    [from, to]: [[f32; 3]; 2],
                    color: [f32; 4],
                    width: f32| {
        let drawn = Line {
            from: Vec3::from(from),
            to: Vec3::from(to),
            color: Vec4::from(color),
            width,
        };
        draws.push_line(&mut stores.shaders, transform, drawn, 0);
    };
    for (y, color, width) in [
        (2.0, [0.9, 0.9, 0.9, 1.0], 1.0),
        (1.75, [0.9, 0.3, 0.3, 1.0], 2.0),
        (1.5, [0.3, 0.9, 0.3, 1.0], 4.0),
        (1.2, [0.3, 0.5, 0.9, 1.0], 8.0),
        (0.9, [0.9, 0.9, 0.9, 1.0], 0.5),
    ] {
        let ends = [[-3.2, y, 0.0], [-0.8, y, 0.0]];
        line(&mut draws, Mat4::IDENTITY, ends, color, width);
    }
    let receding = [[-1.0, -0.8, 2.5], [-1.0, -0.8, -40.0]];
    line(
        &mut draws,
        Mat4::IDENTITY,
        receding,
        [0.1, 0.8, 0.9, 1.0],
        3.0,
    );
    let behind = [[1.0, -1.0, 0.0], [1.0, -1.0, 8.0]];
    line(
        &mut draws,
        Mat4::IDENTITY,
        behind,
        [0.9, 0.2, 0.8, 1.0],
        4.0,
    );
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let hiding =
        Mat4::from_translation(Vec3::new(2.2, -1.4, 0.5)) * Mat4::from_scale(Vec3::splat(0.8));
    draws.push(square, flat, hiding, gray);
    let hidden = [[1.5, -1.4, 0.0], [2.9, -1.4, 0.0]];
    line(
        &mut draws,
        Mat4::IDENTITY,
        hidden,
        [0.9, 0.5, 0.1, 1.0],
        4.0,
    );
    let shown = [[1.8, -1.0, 1.0], [2.5, -1.7, 1.0]];
    line(&mut draws, Mat4::IDENTITY, shown, [0.9, 0.5, 0.1, 1.0], 4.0);
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    draws.push_sprite(Mat4::from_translation(Vec3::new(0.2, 0.2, 0.0)), orange);
    let across = [[-0.6, -0.4, 0.0], [1.0, 0.8, 0.0]];
    line(
        &mut draws,
        Mat4::IDENTITY,
        across,
        [0.2, 0.4, 1.0, 0.5],
        10.0,
    );
    let turned = Mat4::from_scale_rotation_translation(
        Vec3::splat(1.2),
        Quat::from_rotation_z(PI / 6.0),
        Vec3::new(1.8, 1.3, 0.0),
    );
    let yellow = Vec4::new(0.9, 0.8, 0.1, 1.0);
    draws.push_rect(&mut stores.shaders, turned, yellow, 3.0, 0);
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "lines", WIDTH, HEIGHT);
}

/// A line shows as wide as asked at any render scale: 6 pixels of the view, though the view draws
/// fewer.
pub(crate) fn lines_keep_their_width_at_any_render_scale() {
    const SIDE: u32 = 64;
    let mut renderer = renderer(SIDE, SIDE);
    let mut stores = Stores::default();
    let line = Line {
        from: Vec3::new(-2.0, 0.0, 0.0),
        to: Vec3::new(2.0, 0.0, 0.0),
        color: Vec4::ONE,
        width: 6.0,
    };
    let mut draws = Draws::default();
    draws.push_line(&mut stores.shaders, Mat4::IDENTITY, line, 0);
    let (viewport, viewpoint) = (filling([SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for render_scale in [1.0, 0.75, 0.5] {
        let data = RenderData {
            render_scale,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let column = (0..SIDE).map(|y| decoded(pixel_at(&frame, SIDE, [SIDE / 2, y])[0]));
        let wide = column.sum::<f32>();
        assert!(
            (wide - 6.0).abs() < 0.5,
            "at a scale of {render_scale} it shows {wide} pixels wide"
        );
    }
    shut_down(renderer);
}

/// A line lying on a face that slopes across it shows its whole width.
///
/// A gray square, turned 70 degrees from facing the camera, slopes across a red line 8 pixels wide
/// drawn on it. Unbiased, the half of the line where the face comes nearer would be gray.
pub(crate) fn lines_show_whole_over_faces_they_lie_on() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // 70 degrees.
    let turned = Mat4::from_rotation_y(PI * 7.0 / 18.0);
    let mut draws = Draws::default();
    let face = turned * Mat4::from_scale(Vec3::splat(3.0));
    draws.push(square, flat, face, Vec4::new(0.5, 0.5, 0.5, 1.0));
    let line = Line {
        from: Vec3::new(0.0, -1.0, 0.0),
        to: Vec3::new(0.0, 1.0, 0.0),
        color: Vec4::new(0.9, 0.1, 0.1, 1.0),
        width: 8.0,
    };
    draws.push_line(&mut stores.shaders, turned, line, 0);
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let pixels = frame_pixels(&mut renderer);
    let at = |x: u32| {
        let i = ((HEIGHT / 2 * WIDTH + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    // The line covers the 8 pixels about the view's middle, 116 to 123.
    for x in 116..124 {
        let [r, g, _] = at(x);
        assert!(r > 2 * g, "pixel {x} of the line shows {:?}", at(x));
    }
    // The face shows gray a few pixels beside it, on both sides.
    for x in [110, 129] {
        let [r, g, b] = at(x);
        let gray = r.abs_diff(g) <= 2 && g.abs_diff(b) <= 2 && r > 64;
        assert!(gray, "pixel {x} of the face shows {:?}", at(x));
    }
    shut_down(renderer);
}

/// Three runs, each one instanced draw, against their reference.
///
/// The runs are sprites, a mesh band, and sprites in reverse over the band, so one run read as
/// another shows.
///
/// - Each sprite's texture, tint, scale and turn differ from its neighbors'. A sprite drawn with a
///   neighbor's transform or parameters, or not drawn at all, fails the comparison.
/// - The last run has 20,000 sprites, all but six out of view. Only the last frame draws it, in
///   the first frame's slot. An arena merges what it grew into once its slot comes round, so the
///   big run's megabyte lands in a buffer grown mid-frame.
pub(crate) fn batches_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    const BIG: usize = 20_000;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // sRGB.
    let quadrants = [
        [220, 50, 40, 255],
        [240, 200, 40, 255],
        [40, 170, 70, 255],
        [40, 80, 220, 255],
    ];
    let quadrants = (stores.textures)
        .add("quadrants", [2, 2], quadrants.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let (light, dark) = ([240, 240, 240, 255], [20, 20, 20, 255]);
    let checker = [light, dark, dark, light];
    let checker = (stores.textures)
        .add("checker", [2, 2], checker.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let white = Sprite::default().texture;
    let looks = [
        (white, Vec4::new(0.9, 0.4, 0.1, 1.0)),
        (Some(quadrants), Vec4::ONE),
        (Some(checker), Vec4::new(0.3, 0.8, 1.0, 1.0)),
        (white, Vec4::new(0.6, 0.2, 0.9, 1.0)),
        (Some(quadrants), Vec4::new(1.0, 1.0, 1.0, 0.5)),
        (Some(checker), Vec4::new(1.0, 0.9, 0.3, 1.0)),
    ];
    // Each turned 25° more than the one before, wider or taller by turns.
    let sprite = |place: usize, y: f32, look: usize| {
        let (texture, color) = looks[look];
        let size = if place.is_multiple_of(2) {
            Vec3::new(0.8, 0.6, 1.0)
        } else {
            Vec3::new(0.6, 0.8, 1.0)
        };
        let transform = Mat4::from_scale_rotation_translation(
            size,
            Quat::from_rotation_z(math::to_radians(place as f32 * 25.0)),
            Vec3::new(place as f32 - 2.5, y, 0.0),
        );
        let sprite = Sprite {
            color,
            texture,
            sampler: Sampler::NearestClamp,
            ..Sprite::default()
        };
        (transform, sprite)
    };
    // Positions, and a color a draw.
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let band = Mat4::from_scale(Vec3::new(5.8, 0.9, 1.0));
    let slate = Vec4::new(0.25, 0.3, 0.4, 1.0);
    let away = Mat4::from_translation(Vec3::new(100.0, 100.0, 0.0));
    let unseen = Sprite {
        color: Vec4::new(1.0, 0.0, 1.0, 1.0),
        texture: Some(quadrants),
        ..Sprite::default()
    };
    let mut draws = Draws::default();
    // More frames than are in flight, the last in the slot of the first.
    for frame in 0..3 {
        draws.clear();
        for place in 0..6 {
            let (transform, sprite) = sprite(place, 1.2, place);
            draws.push_sprite(transform, sprite);
        }
        draws.push(square, flat, band, slate);
        if frame == 2 {
            for i in 0..BIG {
                // The first and last three are seen.
                let place = match i {
                    0..3 => i,
                    _ if i >= BIG - 3 => i + 6 - BIG,
                    _ => {
                        draws.push_sprite(away, unseen);
                        continue;
                    }
                };
                let (transform, sprite) = sprite(place, -0.7, 5 - place);
                draws.push_sprite(transform, sprite);
            }
        }
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let drew = DrawCounts {
        draws: 3,
        instances: 6 + 1 + BIG,
        triangles: 2 * (6 + 1 + BIG),
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let drawn = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    assert_eq!(drawn, drew, "each run is one instanced draw");
    check(renderer, "batches", WIDTH, HEIGHT);
}

/// Single-channel `R8Unorm` mask textures upload at 1/4 the memory of RGBA8, keep valid mip tails
/// on odd sizes, swizzle to `(1, 1, 1, R)`, and minify smoothly through their mip chain.
pub(crate) fn r8_mask_texture_renders_with_mipmaps_and_quarter_memory() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 80;
    const BUDGET: u64 = 16 << 10;

    let mask_bytes = gg_gpu::TextureFormat::R8Unorm.bytes([512, 341], true);
    let rgba_bytes = gg_gpu::TextureFormat::Rgba8Srgb.bytes([512, 341], true);
    assert_eq!(
        mask_bytes * 4,
        rgba_bytes,
        "R8Unorm mip chain must be exactly 1/4 the byte size of RGBA8"
    );

    let mut renderer = renderer_within(WIDTH, HEIGHT, None, BUDGET);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let viewpoint = pixel_viewpoint(HEIGHT);
    let empty = Draws::default();

    // Upload odd-sized [13, 5] and [512, 341] R8Unorm masks under validation and measure queued
    // streaming bytes against an identical-size RGBA8 mipmapped texture.
    let _odd_mask = stores
        .textures
        .add("odd mask", [13, 5], vec![200u8; 13 * 5], Texels::Mask)
        .expect("odd R8 mask texture");
    let _big_mask = stores
        .textures
        .add("big mask", [512, 341], vec![128u8; 512 * 341], Texels::Mask)
        .expect("512x341 R8 mask texture");
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &empty));
    let mask_remaining = renderer.streaming().bytes;
    assert!(
        mask_remaining > 0,
        "512x341 R8 mask should exceed the 16 KiB single-frame budget"
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &empty);

    let _big_rgba = stores
        .textures
        .add(
            "big rgba",
            [512, 341],
            vec![128u8; 512 * 341 * 4],
            Mipmaps::AlphaWeighted,
        )
        .expect("512x341 RGBA8 texture");
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &empty));
    let rgba_remaining = renderer.streaming().bytes;
    assert!(
        rgba_remaining > mask_remaining * 3,
        "expected RGBA8 streaming bytes ({rgba_remaining}) to be ~4x R8 mask ({mask_remaining})"
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &empty);

    // Half-opaque [64, 64] mask (left half 255, right half 0) and 1-texel checkerboard [64, 64]
    // mask to verify `(1, 1, 1, R)` swizzle on both panels and sprites plus mipmap minification.
    let mut half_pixels = Vec::with_capacity(64 * 64);
    let mut checker_pixels = Vec::with_capacity(64 * 64);
    for y in 0..64u32 {
        for x in 0..64u32 {
            half_pixels.push(if x < 32 { 255 } else { 0 });
            checker_pixels.push(if (x + y).is_multiple_of(2) { 255 } else { 0 });
        }
    }
    let half_mask = stores
        .textures
        .add("half mask", [64, 64], half_pixels, Texels::Mask)
        .expect("half R8 mask");
    let checker_mask = stores
        .textures
        .add("checker mask", [64, 64], checker_pixels, Texels::Mask)
        .expect("checker R8 mask");

    let mut draws = Draws::default();
    let green_panel = Panel {
        mask: Some(half_mask),
        ..Panel::plain(Vec2::splat(48.0), Vec4::new(0.2, 0.8, 0.3, 1.0))
    };
    draws.push_panel(
        &mut stores.shaders,
        Mat4::from_translation(Vec3::new(-48.0, 0.0, 0.0)),
        &green_panel,
    );
    draws.push_sprite(
        Mat4::from_scale(Vec3::new(48.0, 48.0, 1.0)),
        Sprite {
            color: Vec4::new(0.9, 0.2, 0.1, 1.0),
            texture: Some(half_mask),
            ..Sprite::default()
        },
    );
    let minified_checker = Panel {
        mask: Some(checker_mask),
        ..Panel::plain(Vec2::splat(8.0), Vec4::ONE)
    };
    draws.push_panel(
        &mut stores.shaders,
        Mat4::from_translation(Vec3::new(48.0, 0.0, 0.0)),
        &minified_checker,
    );

    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);

    // Panel left half covered in green, right half clear.
    let panel_left = pixel_at(&frame, WIDTH, [20, 40]);
    let panel_right = pixel_at(&frame, WIDTH, [44, 40]);
    assert!(
        panel_left[1] > 200 && panel_left[0] < 140 && panel_left[2] < 160,
        "panel masked left half should be green, got {panel_left:?}"
    );
    assert!(
        close(panel_right, CLEARED),
        "panel masked right half should be clear, got {panel_right:?}"
    );

    // Sprite left half tinted red (proving RGB swizzles to 1 and alpha to R), right half clear.
    let sprite_left = pixel_at(&frame, WIDTH, [68, 40]);
    let sprite_right = pixel_at(&frame, WIDTH, [92, 40]);
    assert!(
        sprite_left[0] > 220 && sprite_left[1] < 140 && sprite_left[2] < 110,
        "sprite left half with R8 mask should tint red via (1,1,1,R) swizzle, got {sprite_left:?}"
    );
    assert!(
        close(sprite_right, CLEARED),
        "sprite right half with R8 mask should be clear, got {sprite_right:?}"
    );

    // 64x64 checkerboard minified to 8x8 averages via mipmaps to ~50% white over CLEAR.
    let checker_mean = linear_mean(&frame, WIDTH, [128, 40], 1);
    assert!(
        (0.40..=0.62).contains(&checker_mean.x)
            && (0.40..=0.62).contains(&checker_mean.y)
            && (0.40..=0.62).contains(&checker_mean.z),
        "minified checkerboard mask should average to ~50% coverage, got linear mean {checker_mean:?}"
    );
}
