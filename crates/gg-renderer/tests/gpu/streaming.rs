//! GPU tests for asset uploads, streaming, reloads, BC7, mipmaps, culling, caps, and skipped frames.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::PI;
use std::fs;
use std::path::Path;
use std::time::Duration;
use std::time::Instant;

use bytemuck::NoUninit;
use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_gpu::harness;
use gg_renderer::{
    AlphaMode, AmbientOcclusion, Antialiasing, Atmosphere, Births, Blend, Bursts, DrawCounts,
    Draws, Emission, EmitterShape, KeptSprite, KeptSprites, Lod, Lods, Map, Material, Mesh,
    MeshDraw, Mipmaps, ModelMesh, ModelVertex, Particles, Pixels, Pose, Projection, Reflections,
    RenderData, RenderLight, RenderLightKind, Renderer, Sampled, Sampler, Settings, Shader,
    SkyImage, Sprite, SpriteSheet, Texels, Texture, UploadPath, Viewpoint, Viewport, Wrap, codes,
};

use crate::support::*;

/// Two squares and a vertex-colored triangle, in part of the image, against its reference.
///
/// Each has its own vertex type, shader and transform. Pixels that differ:
///
/// - matrices transposed or misordered, or meshes out of order: thousands (the first square,
///   turned and scaled, under the triangle);
/// - a draw given another's parameters: a thousand (the second, a `MeshDraw` joining the first's
///   instanced draw);
/// - the view's image shown off its place: thousands.
///
/// The triangle comes in the last of more frames than are in flight, streamed after the rest.
pub(crate) fn meshes_match_their_reference(path: UploadPath) {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(path));
    let mut stores = Stores::default();
    // 40 pixels a unit.
    let viewpoint = Viewpoint {
        position: DVec3::new(1.0, 0.5, 0.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let transform = |scale, turn: f32, [x, y]: [f32; 2]| {
        Mat4::from_scale_rotation_translation(
            Vec3::splat(scale),
            Quat::from_rotation_z(math::to_radians(turn)),
            Vec3::new(x, y, 0.0),
        )
    };
    // Positions, and a color a draw.
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let blue = Vec4::new(0.2, 0.3, 0.8, 1.0);
    draws.push(square, flat, transform(2.5, 30.0, [0.5, 0.5]), blue);
    let orange = Vec4::new(0.9, 0.4, 0.1, 1.0);
    let second = MeshDraw::new(square, flat, orange);
    draws.push_draw(transform(0.8, 0.0, [3.2, 1.8]), &second, 0);
    // Off the corner, to show where the view is.
    let viewport = Viewport {
        origin: [40, 20],
        size: [240, 160],
    };
    for frame in 0..3 {
        if frame == 2 {
            // Positions, then colors; no parameters.
            let colored = (stores.shaders)
                .add::<[f32; 7], ()>("vertex color", &shader("vertex_color.slang"), Blend::Opaque)
                .expect("a shader");
            let corner = |[x, y, z]: [f32; 3], [r, g, b, a]: [f32; 4]| [x, y, z, r, g, b, a];
            // Pointing up.
            let vertices = [
                corner([0.0, 0.5, 0.0], [1.0, 0.0, 0.0, 1.0]),
                corner([0.5, -0.5, 0.0], [0.0, 1.0, 0.0, 1.0]),
                corner([-0.5, -0.5, 0.0], [0.0, 0.0, 1.0, 1.0]),
            ];
            let triangle = (stores.meshes)
                .add("triangle", &vertices, &[0, 1, 2])
                .expect("a mesh");
            draws.push(triangle, colored, transform(2.0, 0.0, [1.0, 0.5]), ());
        }
        let data = stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    check(renderer, "meshes", WIDTH, HEIGHT);
}

/// What `textured.slang` takes with each draw.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Sampling {
    texture: Texture,
    sampler: u32,
}

/// Two textured squares against their reference.
///
/// A checkerboard is tiled on a square, then a texture with alpha is drawn over it and over the
/// clear color. Each draw names its texture and sampler. What shows a fault:
///
/// - sharp tiles, twice each way: a sampler that is ignored clamps and blurs;
/// - a third color at the top left: a flip moves it;
/// - the white texture in slot 0, never drawn: wrong slots show it or each other;
/// - texels opaque, half, a quarter and wholly transparent: blending as opaque or premultiplied
///   changes thousands of pixels;
/// - sRGB: sampled undecoded, colors come out brighter.
///
/// The one with alpha comes in the last frame, streamed after the other.
pub(crate) fn textures_match_their_reference(path: UploadPath) {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(path));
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
    // Positions, then texture coordinates.
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Alpha)
        .expect("a shader");
    // A unit square, its texture upright, over texture coordinates 0 to `extent`.
    let mut square = |name, extent: f32| {
        let corners = [
            [-0.5, -0.5, 0.0, 0.0, extent],
            [0.5, -0.5, 0.0, extent, extent],
            [0.5, 0.5, 0.0, extent, 0.0],
            [-0.5, 0.5, 0.0, 0.0, 0.0],
        ];
        (stores.meshes)
            .add(name, &corners, &[0, 1, 2, 2, 3, 0])
            .expect("a mesh")
    };
    let tiled = square("tiled square", 2.0);
    let plain = square("square", 1.0);
    // 2 units across, at `x`.
    let place =
        |x| Mat4::from_translation(Vec3::new(x, 0.0, 0.0)) * Mat4::from_scale(Vec3::splat(2.0));

    // sRGB: red and blue, yellow at the top left.
    let checkerboard: Vec<u8> = (0..16)
        .flat_map(|i| match (i % 4, i / 4) {
            (0, 0) => [250, 220, 60, 255],
            (x, y) if (x + y) % 2 == 0 => [200, 60, 40, 255],
            _ => [40, 90, 200, 255],
        })
        .collect();
    let checkerboard = (stores.textures)
        .add("checkerboard", [4, 4], &checkerboard, Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    // Pixels 40 to 120, 10 a texel.
    let sampling = Sampling {
        texture: checkerboard,
        sampler: Sampler::NearestRepeat.index(),
    };
    draws.push(tiled, textured, place(-1.0), sampling);
    for frame in 0..3 {
        if frame == 2 {
            // White opaque and half; red a quarter opaque, and nothing.
            let pixels = [
                [255, 255, 255, 255],
                [255, 255, 255, 128],
                [255, 0, 0, 64],
                [0, 0, 0, 0],
            ];
            let translucent = (stores.textures)
                .add("translucent", [2, 2], pixels.as_flattened(), Mipmaps::None)
                .expect("a texture");
            // Over the checkerboard's right half and the clear color, 40 pixels a texel.
            let sampling = Sampling {
                texture: translucent,
                sampler: Sampler::NearestClamp.index(),
            };
            draws.push(plain, textured, place(0.0), sampling);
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
    check(renderer, "textures", WIDTH, HEIGHT);
}

/// A sprite sheet's cells, packed edge to edge and magnified, against their reference.
///
/// Each cell's hue differs from its neighbors', so sampling past a cell's edge shows.
///
/// - Linear and nearest: cells side by side, turned or flipped; a rectangle across cells; and a
///   rectangle cutting texels 0.3 in.
/// - Only linear: a cell of a sheet whose edges' coordinates round to just past them; the sheet
///   tiled past its edge, its edge texels not blending with those they'd wrap to; and a rectangle
///   of no width.
///
/// Every edge falls between pixels. On a pixel's center, a nearest sampler takes the neighbor or
/// not, depending on how the GPU rounds. So the linear sprites check the shader's bounds, which are
/// the same for both samplers. The odd sizes, 8 by 4 and 46 by 2, check that each upload path
/// copies rows whole.
pub(crate) fn sheets_match_their_reference(path: UploadPath) {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(path));
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 5.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // 4 by 2 cells, sRGB, each lightest at its top left and darkest at its bottom right.
    let hues: [[u8; 3]; 8] = [
        [220, 40, 40],
        [40, 200, 220],
        [230, 210, 40],
        [40, 60, 220],
        [40, 190, 60],
        [210, 50, 200],
        [60, 60, 70],
        [240, 140, 30],
    ];
    let pixels: Vec<u8> = (0..32_usize)
        .flat_map(|i| {
            let (x, y) = (i % 8, i / 8);
            let shade = 1.0 - 0.2 * (x % 2 + y % 2) as f32;
            let [r, g, b] = hues[y / 2 * 4 + x / 2].map(|c| (f32::from(c) * shade) as u8);
            [r, g, b, 255]
        })
        .collect();
    let sheet = SpriteSheet {
        texture: (stores.textures.add("sheet", [8, 4], &pixels, Mipmaps::None)).expect("a texture"),
        size: [8, 4],
        cell: [2, 2],
    };
    // 23 cells, yellow and blue by turns. Cell 14's edges are texels 28 and 30. Their coordinates,
    // multiplied by 46, come to 27.999998 and 30.000002.
    let strip: Vec<u8> = (0..92_usize)
        .flat_map(|i| {
            if i % 46 / 2 % 2 == 0 {
                [230, 210, 40, 255]
            } else {
                [40, 60, 220, 255]
            }
        })
        .collect();
    let strip = SpriteSheet {
        texture: (stores.textures.add("strip", [46, 2], &strip, Mipmaps::None)).expect("a texture"),
        size: [46, 2],
        cell: [2, 2],
    };
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2], turn: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(width, height, 1.0),
            Quat::from_rotation_z(turn),
            Vec3::new(x, y, 0.0),
        )
    };
    let mut flipped = sheet.sprite([2, 0], [1, 1]);
    let [top_left, bottom_right] = flipped.rect;
    flipped.rect = [
        Vec2::new(bottom_right.x, top_left.y),
        Vec2::new(top_left.x, bottom_right.y),
    ];
    let mut draws = Draws::default();
    // 16 pixels a texel.
    for (y, sampler, turns) in [
        (1.8, Sampler::LinearClamp, [0.0, 0.0]),
        (0.6, Sampler::NearestClamp, [FRAC_PI_2, PI]),
    ] {
        let cells = [
            (
                sheet.sprite([1, 0], [1, 1]),
                [-2.2, y],
                [0.8, 0.8],
                turns[0],
            ),
            (
                sheet.sprite([2, 1], [1, 1]),
                [-1.0, y],
                [0.8, 0.8],
                turns[1],
            ),
            (sheet.sprite([1, 1], [2, 1]), [0.6, y], [1.6, 0.8], 0.0),
            (flipped, [2.2, y], [0.8, 0.8], 0.0),
        ];
        for (sprite, at, size, turn) in cells {
            draws.push_sprite(place(at, size, turn), Sprite { sampler, ..sprite });
        }
    }
    // Texels 1 to 5 across, 1 to 3 down.
    let pixel_cells = SpriteSheet {
        cell: [1, 1],
        ..sheet
    };
    let across = pixel_cells.sprite([1, 1], [4, 2]);
    draws.push_sprite(place([-1.8, -0.6], [1.6, 0.8], 0.0), across);
    // 20 pixels a texel: 6 pixels of each edge show the texel it cuts.
    let cut = Sprite {
        texture: Some(sheet.texture),
        rect: [
            Vec2::new(1.7 / 8.0, 0.7 / 4.0),
            Vec2::new(3.3 / 8.0, 2.3 / 4.0),
        ],
        ..Sprite::default()
    };
    for (x, sampler) in [(0.0, Sampler::NearestClamp), (1.6, Sampler::LinearClamp)] {
        draws.push_sprite(place([x, -0.6], [0.8, 0.8], 0.0), Sprite { sampler, ..cut });
    }
    let between = strip.sprite([14, 0], [1, 1]);
    draws.push_sprite(place([-2.0, -1.8], [1.2, 0.8], 0.0), between);
    // Texels 6 to 10 across, past the sheet's right edge.
    let tiled = Sprite {
        texture: Some(sheet.texture),
        rect: [Vec2::new(0.75, 0.0), Vec2::new(1.25, 1.0)],
        sampler: Sampler::LinearRepeat,
        ..Sprite::default()
    };
    draws.push_sprite(place([-0.4, -1.8], [1.2, 0.8], 0.0), tiled);
    // On the edge between texels 3 and 4.
    let line = Sprite {
        texture: Some(sheet.texture),
        rect: [Vec2::new(0.5, 0.0), Vec2::new(0.5, 1.0)],
        ..Sprite::default()
    };
    draws.push_sprite(place([0.8, -1.8], [0.4, 0.8], 0.0), line);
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
    check(renderer, "sheets", WIDTH, HEIGHT);
}

/// A 64 MiB texture of one color, streamed over four frames, shows in every pixel once drawable.
///
/// So each part copied whole rows.
pub(crate) fn a_large_texture_draws_once_streamed(path: UploadPath) {
    const SIDE: u32 = 32;
    const TEXELS: u32 = 4096;
    // sRGB-encoded.
    const COLOR: [u8; 4] = [200, 80, 40, 255];
    let mut renderer = renderer_uploading(SIDE, SIDE, Some(path));
    let mut stores = Stores::default();
    // Positions, then texture coordinates.
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    // The whole view, 2 units square.
    let corners = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let pixels = COLOR.repeat((TEXELS * TEXELS) as usize);
    let large = (stores.textures)
        .add("large", [TEXELS, TEXELS], &pixels, Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let sampling = Sampling {
        texture: large,
        sampler: Sampler::NearestClamp.index(),
    };
    draws.push(square, textured, Mat4::IDENTITY, sampling);
    let viewpoint = Viewpoint::default();
    let data = stores.data(filling([SIDE, SIDE]), viewpoint, &draws);
    render_without_ui(&mut renderer, data);
    // Still streaming, with whatever else isn't drawable yet.
    let streaming = renderer.streaming();
    assert!(
        streaming.assets >= 1 && streaming.bytes < 64 << 20 && streaming.bytes >= 48 << 20,
        "a frame of the default budget copied: {streaming:?}"
    );
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    let pixels = frame_pixels(&mut renderer);
    shut_down(renderer);
    for pixel in pixels.as_chunks::<4>().0 {
        assert!(
            close(*pixel, COLOR),
            "read back {pixel:?}, expected {COLOR:?}"
        );
    }
}

/// What a pixel of [`large_assets_stream_over_frames_within_the_budget`] shows.
///
/// It shows the clear color while its mesh isn't drawable, the stand-in while its texture isn't,
/// then its own color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shows {
    Clear,
    StandIn,
    Own,
}

/// Streams three assets at 64 KiB a frame, reading back a pixel of each every frame.
///
/// The assets are a texture of colors (256 KiB), a texture of data (96 KiB) and a mesh (324 KiB).
/// Each pixel shows, in order:
///
/// - colors: the clear color while its mesh isn't drawable, the stand-in's white, then its own;
/// - data: the clear color until its own. Its stand-in's zeros are transparent, and shaders
///   discard transparent texels, like text's does;
/// - the mesh: the clear color, then its own.
///
/// What's streaming counts down, and nothing undrawable is counted drawn.
pub(crate) fn large_assets_stream_over_frames_within_the_budget(path: UploadPath) {
    const SIDE: u32 = 64;
    const GRID: u32 = 96;
    // sRGB-encoded, and data.
    const COLORS: [[u8; 4]; 2] = [[200, 80, 40, 255], [40, 160, 220, 255]];
    let mut renderer = renderer_within(SIDE, SIDE, Some(path), SMALL_BUDGET);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    // Opaque, so data's zeros show black.
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    let corners = [
        [-0.5, -0.5, 0.0, 0.0, 1.0],
        [0.5, -0.5, 0.0, 1.0, 1.0],
        [0.5, 0.5, 0.0, 1.0, 0.0],
        [-0.5, 0.5, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let vertices: Vec<[f32; 3]> = (0..GRID * GRID)
        .map(|i| {
            let (x, y) = (i % GRID, i / GRID);
            let along = |at: u32| at as f32 / (GRID - 1) as f32 - 0.5;
            [along(x), along(y), 0.0]
        })
        .collect();
    let indices: Vec<u32> = (0..(GRID - 1) * (GRID - 1))
        .flat_map(|cell| {
            let (x, y) = (cell % (GRID - 1), cell / (GRID - 1));
            let at = |dx, dy| (y + dy) * GRID + x + dx;
            [at(0, 0), at(1, 0), at(1, 1), at(1, 1), at(0, 1), at(0, 0)]
        })
        .collect();
    let dense = (stores.meshes)
        .add("dense", &vertices, &indices)
        .expect("a mesh");
    let large = COLORS[0].repeat(256 * 256);
    let large = (stores.textures)
        .add("large", [256, 256], &large, Mipmaps::None)
        .expect("a texture");
    let field = COLORS[1].repeat(192 * 128);
    let field = (stores.textures)
        .add("field", [192, 128], &field, Texels::Data)
        .expect("a texture");
    let mesh_bytes = (vertices.len() * 12 + indices.len() * 4) as u64;
    let total = mesh_bytes + 256 * 256 * 4 + 192 * 128 * 4;
    let viewpoint = Viewpoint::default();
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let mut draws = Draws::default();
    let nearest = Sampler::NearestClamp.index();
    let sampling = |texture| Sampling {
        texture,
        sampler: nearest,
    };
    draws.push(
        square,
        textured,
        place([-0.5, 0.5], [1.0, 1.0]),
        sampling(large),
    );
    draws.push(
        square,
        textured,
        place([0.5, 0.5], [1.0, 1.0]),
        sampling(field),
    );
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    draws.push(dense, flat, place([0.0, -0.5], [2.0, 1.0]), gray);
    let mut shown: [Vec<Shows>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut streaming = Vec::new();
    let mut instances = Vec::new();
    for _ in 0..200 {
        let data = stores.data(filling([SIDE, SIDE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        streaming.push(renderer.streaming());
        instances.push(renderer.drawn().instances);
        let frame = frame_pixels(&mut renderer);
        let zeros = [0, 0, 0, 0];
        // Alpha isn't read: where the zeros draw, alpha is the view pass's.
        let rgb = |pixel: [u8; 4]| [pixel[0], pixel[1], pixel[2], 255];
        let shows = |at: [u32; 2], own: [u8; 4], stand_in: [u8; 4]| {
            let pixel = rgb(pixel_at(&frame, SIDE, at));
            if close(pixel, CLEARED) {
                Shows::Clear
            } else if close(pixel, rgb(stand_in)) {
                Shows::StandIn
            } else if close(pixel, own) {
                Shows::Own
            } else {
                panic!("by {path}: {pixel:?} at {at:?} is none of the colors expected")
            }
        };
        let data = COLORS[1].map(|channel| encoded(f32::from(channel) / 255.0));
        shown[0].push(shows([16, 16], COLORS[0], [255; 4]));
        shown[1].push(shows([48, 16], rgb(data), zeros));
        shown[2].push(shows([32, 48], [188, 188, 188, 255], [255; 4]));
        if renderer.streaming().is_empty() {
            break;
        }
    }
    // What each frame drew comes back two frames later.
    for _ in 0..2 {
        let data = stores.data(filling([SIDE, SIDE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        instances.push(renderer.drawn().instances);
    }
    let instances = &instances[2..];
    shut_down(renderer);
    let frames = streaming.len();
    assert!(
        frames >= (total / SMALL_BUDGET) as usize && frames < 200,
        "by {path}: {frames} frames for {total} bytes"
    );
    // Each pixel shows its phases in order, and the texture shows the white stand-in for at least
    // a frame.
    for (i, shown) in shown.iter().enumerate() {
        let phases: Vec<Shows> = shown.chunk_by(|a, b| a == b).map(|run| run[0]).collect();
        let expected: &[Shows] = match (i, phases.first()) {
            (0, Some(Shows::Clear)) => &[Shows::Clear, Shows::StandIn, Shows::Own],
            (0, _) => &[Shows::StandIn, Shows::Own],
            _ => &[Shows::Clear, Shows::Own],
        };
        assert_eq!(phases, expected, "by {path}: pixel {i} showed {shown:?}");
    }
    // Bytes left fall from under the total to 0.
    assert!(streaming[0].bytes < total, "by {path}: {:?}", streaming[0]);
    for pair in streaming.windows(2) {
        assert!(
            pair[1].bytes <= pair[0].bytes && pair[1].assets <= pair[0].assets,
            "by {path}: {pair:?}"
        );
    }
    let last = streaming.last().expect("a frame");
    assert_eq!((last.assets, last.bytes), (0, 0), "by {path}");
    // The dense mesh isn't counted until drawable.
    assert_eq!(*instances.last().expect("a frame"), 3, "by {path}");
    assert!(instances[0] < 3, "by {path}: {instances:?}");
}

/// Replaces a texture and a mesh with larger ones, streamed over frames.
///
/// Each frame draws the old asset, never the stand-in, until the new one is drawable. The new mesh
/// covers only the left half.
pub(crate) fn a_reload_draws_the_old_until_the_new_is_drawable(path: UploadPath) {
    const SIDE: u32 = 16;
    const GRID: u32 = 96;
    let mut renderer = renderer_within(SIDE, SIDE, Some(path), SMALL_BUDGET);
    let mut stores = Stores::default();
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    // The whole view, 2 units square: positions, then texture coordinates.
    let whole = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &whole, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
    let texture = (stores.textures)
        .add("color", [2, 2], red.repeat(4), Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let sampling = Sampling {
        texture,
        sampler: Sampler::NearestClamp.index(),
    };
    draws.push(square, textured, Mat4::IDENTITY, sampling);
    let viewpoint = Viewpoint::default();
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    let left_and_right = |renderer: &mut Renderer| {
        let frame = frame_pixels(renderer);
        [[SIDE / 4, SIDE / 2], [SIDE * 3 / 4, SIDE / 2]].map(|at| pixel_at(&frame, SIDE, at))
    };
    assert_eq!(left_and_right(&mut renderer), [red, red], "by {path}");
    // The left half.
    let vertices: Vec<[f32; 5]> = (0..GRID * GRID)
        .map(|i| {
            let (x, y) = (i % GRID, i / GRID);
            let along = |at: u32| at as f32 / (GRID - 1) as f32;
            [
                along(x) - 1.0,
                along(y) * 2.0 - 1.0,
                0.0,
                along(x),
                1.0 - along(y),
            ]
        })
        .collect();
    let indices: Vec<u32> = (0..(GRID - 1) * (GRID - 1))
        .flat_map(|cell| {
            let (x, y) = (cell % (GRID - 1), cell / (GRID - 1));
            let at = |dx, dy| (y + dy) * GRID + x + dx;
            [at(0, 0), at(1, 0), at(1, 1), at(1, 1), at(0, 1), at(0, 0)]
        })
        .collect();
    (stores.meshes)
        .replace("square", square, &vertices, &indices)
        .expect("the mesh replaced");
    (stores.textures)
        .replace(
            "color",
            texture,
            [256, 256],
            green.repeat(256 * 256),
            Mipmaps::None,
        )
        .expect("the texture replaced");
    let (mut texture_at, mut mesh_at) = (None, None);
    for frame in 0..200 {
        let data = stores.data(filling([SIDE, SIDE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        let [left, right] = left_and_right(&mut renderer);
        if left == green && texture_at.is_none() {
            texture_at = Some(frame);
        }
        if close(right, CLEARED) && mesh_at.is_none() {
            mesh_at = Some(frame);
        }
        let expected_left = if texture_at.is_some() { green } else { red };
        assert_eq!(left, expected_left, "by {path}, frame {frame}");
        let expected_right = if mesh_at.is_some() {
            CLEARED
        } else {
            expected_left
        };
        assert!(
            close(right, expected_right),
            "by {path}, frame {frame}: {right:?}"
        );
        if renderer.streaming().is_empty() {
            break;
        }
    }
    assert!(
        renderer.streaming().is_empty(),
        "by {path}: still streaming after 200 frames: {:?}",
        renderer.streaming()
    );
    assert!(
        texture_at.is_some_and(|at| at >= 3) && mesh_at.is_some_and(|at| at >= 3),
        "by {path}: the texture showed at {texture_at:?} and the mesh at {mesh_at:?}"
    );
    assert_eq!(left_and_right(&mut renderer)[0], green, "by {path}");
    shut_down(renderer);
}

/// BC7 textures sample as their blocks decode.
///
/// - One level of 13 by 5 texels, whose blocks cover its edges.
/// - A chain, sampled trilinearly at its third level.
/// - RGBA8 in place of the first texture, then BC7 in place of that.
pub(crate) fn bc7_textures_sample_as_their_blocks(path: UploadPath) {
    const SIDE: u32 = 16;
    const COLORS: [[u8; 4]; 4] = [
        [201, 81, 41, 255],
        [21, 161, 61, 255],
        [41, 91, 221, 255],
        [233, 211, 33, 255],
    ];
    let mut renderer = renderer_uploading(SIDE, SIDE, Some(path));
    let mut stores = Stores::default();
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    // The whole view, 2 units square: positions, then texture coordinates.
    let corners = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let blocks = |count: usize, color| bc7_block(color).repeat(count);
    let one = Texels::Bc7 { mipmapped: false };
    let chain = Texels::Bc7 { mipmapped: true };
    // 4x2 blocks.
    let level = (stores.textures)
        .add("level", [13, 5], blocks(8, COLORS[0]), one)
        .expect("a texture");
    // 16x16 blocks, 8x8, 4x4, 2x2, then three of one; the first a color, the rest another.
    let rest = [64, 16, 4, 1, 1, 1]
        .map(|count| blocks(count, COLORS[2]))
        .concat();
    let levels = [blocks(256, COLORS[1]), rest].concat();
    let chained = (stores.textures)
        .add("chain", [64, 64], levels, chain)
        .expect("a texture");
    let viewpoint = Viewpoint::default();
    let mut frame = |stores: &mut Stores, texture, sampler, expected: [u8; 4], what: &str| {
        let mut draws = Draws::default();
        let sampling = Sampling { texture, sampler };
        draws.push(square, textured, Mat4::IDENTITY, sampling);
        settle(
            &mut renderer,
            stores,
            filling([SIDE, SIDE]),
            viewpoint,
            &draws,
        );
        let pixels = frame_pixels(&mut renderer);
        for pixel in pixels.as_chunks::<4>().0 {
            assert!(
                close(*pixel, expected),
                "{what}: read back {pixel:?}, expected {expected:?}"
            );
        }
    };
    let nearest = Sampler::NearestClamp.index();
    frame(&mut stores, level, nearest, COLORS[0], "a level");
    let trilinear = Wrap::Clamp.anisotropic();
    frame(
        &mut stores,
        chained,
        trilinear,
        COLORS[2],
        "a chain's third level",
    );
    let replaced =
        (stores.textures).replace("level", level, [2, 2], COLORS[3].repeat(4), Mipmaps::None);
    replaced.expect("RGBA8 in place of BC7");
    frame(
        &mut stores,
        level,
        nearest,
        COLORS[3],
        "RGBA8 in place of BC7",
    );
    let replaced = (stores.textures).replace(
        "level",
        level,
        [5, 5],
        [blocks(4, COLORS[1]), blocks(2, COLORS[1])].concat(),
        chain,
    );
    replaced.expect("BC7 in place of RGBA8");
    frame(
        &mut stores,
        level,
        nearest,
        COLORS[1],
        "BC7 in place of RGBA8",
    );
    shut_down(renderer);
}

/// A mesh and texture replaced while earlier frames may still draw them.
///
/// The new ones draw once they are there. Validation, including synchronization validation, sees
/// the old ones go only once the GPU is done.
pub(crate) fn replaced_meshes_and_textures_draw_once_they_are_there(path: UploadPath) {
    const SIZE: u32 = 16;
    let mut renderer = renderer_uploading(SIZE, SIZE, Some(path));
    let mut stores = Stores::default();
    // Positions, then texture coordinates.
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    // The whole view, 2 units square.
    let whole = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let indices = [0, 1, 2, 2, 3, 0];
    let square = (stores.meshes)
        .add("square", &whole, &indices)
        .expect("a mesh");
    let red = [255, 0, 0, 255].repeat(4);
    let texture = (stores.textures)
        .add("color", [2, 2], &red, Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let sampling = Sampling {
        texture,
        sampler: Sampler::NearestClamp.index(),
    };
    draws.push(square, textured, Mat4::IDENTITY, sampling);
    let viewpoint = Viewpoint::default();
    let left_and_right = |renderer: &mut Renderer| {
        let pixels = (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back");
        let at = |x: u32| {
            let at = ((SIZE / 2 * SIZE + x) * 4) as usize;
            <[u8; 4]>::try_from(&pixels[at..at + 4]).expect("a pixel")
        };
        [at(SIZE / 4), at(SIZE * 3 / 4)]
    };
    let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
    for frame in 0..6 {
        if frame == 3 {
            let left_half = whole.map(|[x, y, z, u, v]| [x.min(0.0), y, z, u, v]);
            (stores.meshes)
                .replace("square", square, &left_half, &indices)
                .expect("the mesh replaced");
            let pixels = green.repeat(4 * 4);
            (stores.textures)
                .replace("color", texture, [4, 4], &pixels, Mipmaps::Averaged)
                .expect("the texture replaced");
        }
        let data = stores.data(filling([SIZE, SIZE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        // Reading back waits for the GPU, so no frame reads back just before the replacements.
        match frame {
            0 => {
                settle(
                    &mut renderer,
                    &mut stores,
                    filling([SIZE, SIZE]),
                    viewpoint,
                    &draws,
                );
                assert_eq!(left_and_right(&mut renderer), [red, red], "red");
            }
            3 | 5 => {
                settle(
                    &mut renderer,
                    &mut stores,
                    filling([SIZE, SIZE]),
                    viewpoint,
                    &draws,
                );
                let [left, right] = left_and_right(&mut renderer);
                assert_eq!(left, green, "green on the left");
                assert!(![red, green].contains(&right), "the clear color, {right:?}");
            }
            _ => {}
        }
    }
    shut_down(renderer);
}

/// A written texture reserved shows its stand-in until its first write, then its image: cleared to
/// transparent zeros, but where written.
///
/// Validation, synchronization included, sees the slot switch images between frames that may
/// still sample the stand-in.
pub(crate) fn a_reserved_written_texture_shows_its_stand_in_until_its_first_write() {
    const SIZE: u32 = 16;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    let whole = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &whole, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let page = (stores.textures)
        .reserve_written("page", [4, 4], Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let sampling = Sampling {
        texture: page,
        sampler: Sampler::NearestClamp.index(),
    };
    draws.push(square, textured, Mat4::IDENTITY, sampling);
    let viewpoint = Viewpoint::default();
    let left_and_right = |renderer: &mut Renderer| {
        let pixels = (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back");
        let at = |x: u32| {
            let at = ((SIZE / 2 * SIZE + x) * 4) as usize;
            <[u8; 4]>::try_from(&pixels[at..at + 4]).expect("a pixel")
        };
        [at(SIZE / 4), at(SIZE * 3 / 4)]
    };
    let (white, red) = ([255; 4], [255, 0, 0, 255]);
    for frame in 0..6 {
        if frame == 3 {
            stores
                .textures
                .write(page, [0, 0], [2, 4], &red.repeat(2 * 4));
        }
        let data = stores.data(filling([SIZE, SIZE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        if frame == 0 || frame == 3 || frame == 5 {
            settle(
                &mut renderer,
                &mut stores,
                filling([SIZE, SIZE]),
                viewpoint,
                &draws,
            );
            let [left, right] = left_and_right(&mut renderer);
            if frame == 0 {
                assert_eq!([left, right], [white; 2], "the stand-in");
            } else {
                assert_eq!(left, red, "written on the left, frame {frame}");
                // Transparent zeros, which draw nothing over the clear color.
                assert!(![red, white].contains(&right), "the clear color, {right:?}");
            }
        }
    }
    shut_down(renderer);
}

/// The view's sky streams before a texture that queued ahead of it, because the sky lights the view.
pub(super) fn a_sky_streams_before_what_queued_ahead_of_it() {
    const SIDE: u32 = 16;
    let mut renderer = renderer_within(SIDE, SIDE, None, SMALL_BUDGET);
    let mut stores = Stores::default();
    // 16 frames' budget.
    (stores.textures)
        .add("large", [512, 512], vec![255; 512 * 512 * 4], Mipmaps::None)
        .expect("a texture");
    let texture = sky_texture(&mut stores.textures, [16, 8], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture,
        luminance: 1.0,
        rotation: 0.0,
    });
    let draws = Draws::default();
    let left = (0..200).find_map(|_| {
        let data = stores.data(filling([SIDE, SIDE]), Viewpoint::default(), &draws);
        render_without_ui(&mut renderer, data);
        let pixel = pixel_at(&frame_pixels(&mut renderer), SIDE, [SIDE / 2; 2]);
        (!close(pixel, CLEARED)).then(|| renderer.streaming())
    });
    shut_down(renderer);
    let left = left.expect("the sky shows");
    assert_eq!(left.assets, 1, "the sky shows first: {left:?}");
}

/// Removed assets draw nothing or their stand-in.
///
/// - A removed texture shows its stand-in. A removed mesh or shader draws nothing and counts no
///   draw.
/// - Removing again does nothing. An image or vertices for a removed asset are dropped.
/// - A texture removed while it streams shows the stand-in at once. A texture replaced while it
///   streams streams the replacement from the start.
pub(crate) fn removed_assets_draw_nothing_or_their_stand_in() {
    const SIDE: u32 = 64;
    let mut renderer = renderer_within(SIDE, SIDE, None, SMALL_BUDGET);
    let mut stores = Stores::default();
    let flat = |stores: &mut Stores, name| {
        (stores.shaders)
            .add::<[f32; 3], Vec4>(name, &shader("flat_color.slang"), Blend::Opaque)
            .expect("a shader")
    };
    let (flat_a, flat_b) = (flat(&mut stores, "flat a"), flat(&mut stores, "flat b"));
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    let corners = [
        [-0.5, -0.5, 0.0, 0.0, 1.0],
        [0.5, -0.5, 0.0, 1.0, 1.0],
        [0.5, 0.5, 0.0, 1.0, 0.0],
        [-0.5, 0.5, 0.0, 0.0, 0.0],
    ];
    let indices = [0, 1, 2, 2, 3, 0];
    let textured_square = (stores.meshes)
        .add("textured square", &corners, &indices)
        .expect("a mesh");
    let (plain_a, plain_b) = (square(&mut stores.meshes), square(&mut stores.meshes));
    let red = [255, 0, 0, 255];
    let texture = (stores.textures)
        .add("red", [2, 2], red.repeat(4), Mipmaps::None)
        .expect("a texture");
    let viewpoint = Viewpoint::default();
    // A quadrant each, the last for a texture that streams.
    let place = |[x, y]: [f32; 2]| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let sampling = |texture| Sampling {
        texture,
        sampler: Sampler::NearestClamp.index(),
    };
    let scene = |streamed: Option<Texture>| {
        let mut draws = Draws::default();
        draws.push(
            textured_square,
            textured,
            place([-0.5, 0.5]),
            sampling(texture),
        );
        let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
        draws.push(plain_a, flat_a, place([0.5, 0.5]), gray);
        draws.push(plain_b, flat_b, place([-0.5, -0.5]), gray);
        if let Some(streamed) = streamed {
            draws.push(
                textured_square,
                textured,
                place([0.5, -0.5]),
                sampling(streamed),
            );
        }
        draws
    };
    let pixels = [[16, 16], [48, 16], [16, 48], [48, 48]];
    let shown = |renderer: &mut Renderer| {
        let frame = frame_pixels(renderer);
        pixels.map(|at| pixel_at(&frame, SIDE, at))
    };
    // The gray, linear 0.5, encodes to 187.5, which drivers round either way.
    let shows = |renderer: &mut Renderer, colors: [[u8; 4]; 4], what: &str| {
        let shown = shown(renderer);
        let matched = (shown.iter().zip(colors)).all(|(&pixel, color)| close(pixel, color));
        assert!(matched, "{what}: {shown:?}, not {colors:?}");
    };
    let (white, gray) = ([255; 4], [188, 188, 188, 255]);
    let draws = scene(None);
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    shows(&mut renderer, [red, gray, gray, CLEARED], "drawn");
    let drawn = drawn_again(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(drawn.instances, 3);

    stores.textures.remove(texture);
    stores.textures.remove(texture);
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let removed = [white, gray, gray, CLEARED];
    shows(&mut renderer, removed, "the texture removed");
    let drawn = drawn_again(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(drawn.instances, 3);
    stores.meshes.remove(plain_a);
    stores.meshes.remove(plain_a);
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let removed = [white, CLEARED, gray, CLEARED];
    shows(&mut renderer, removed, "the mesh removed");
    let drawn = drawn_again(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(drawn.instances, 2);
    stores.shaders.remove(flat_b);
    stores.shaders.remove(flat_b);
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let removed = [white, CLEARED, CLEARED, CLEARED];
    shows(&mut renderer, removed, "the shader removed");
    let drawn = drawn_again(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(drawn.instances, 1);
    // An image and vertices for what's removed change nothing.
    (stores.textures)
        .replace("red", texture, [2, 2], red.repeat(4), Mipmaps::None)
        .expect("checked, then dropped");
    let quarter = corners.map(|[x, y, z, ..]| [x / 2.0, y / 2.0, z]);
    (stores.meshes)
        .replace("plain a", plain_a, &quarter, &indices)
        .expect("checked, then dropped");
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    shows(&mut renderer, removed, "dropped");

    // Removed after a frame streams part of it.
    let green = [0, 255, 0, 255];
    let streamed = (stores.textures)
        .add(
            "streamed",
            [256, 256],
            green.repeat(256 * 256),
            Mipmaps::None,
        )
        .expect("a texture");
    let draws = scene(Some(streamed));
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    assert_eq!(renderer.streaming().assets, 1);
    assert_eq!(
        shown(&mut renderer)[3],
        white,
        "the stand-in while it streams"
    );
    stores.textures.remove(streamed);
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    assert!(
        renderer.streaming().is_empty(),
        "{:?}",
        renderer.streaming()
    );
    for _ in 0..3 {
        render_without_ui(
            &mut renderer,
            stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
        );
        assert_eq!(shown(&mut renderer)[3], white, "removed while it streamed");
    }

    // Replaced after a frame streams part of it.
    let blue = [0, 0, 255, 255];
    let replaced = (stores.textures)
        .add(
            "replaced",
            [256, 256],
            green.repeat(256 * 256),
            Mipmaps::None,
        )
        .expect("a texture");
    let draws = scene(Some(replaced));
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let before = renderer.streaming();
    assert!(
        before.assets == 1 && before.bytes < 256 * 256 * 4,
        "{before:?}"
    );
    (stores.textures)
        .replace(
            "replaced",
            replaced,
            [256, 256],
            blue.repeat(256 * 256),
            Mipmaps::None,
        )
        .expect("the texture replaced");
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let after = renderer.streaming();
    assert!(
        after.assets == 1
            && after.bytes < 256 * 256 * 4
            && after.bytes >= 256 * 256 * 4 - SMALL_BUDGET,
        "the replacement alone, a part in: {after:?}"
    );
    assert_eq!(
        shown(&mut renderer)[3],
        white,
        "the stand-in until the replacement"
    );
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(shown(&mut renderer)[3], blue, "the replacement");
    shut_down(renderer);
}

/// The sides of [`misfit_draws`]' frames.
const MISFIT_SIDE: u32 = 64;

/// What `renderer` shows of a gray square at the top left and of a draw at the top right that
/// `put` puts there, as `stores` add them.
///
/// `put` takes the draw's transform. The square is `square` drawn with `flat`.
fn misfit_draws(
    renderer: &mut Renderer,
    stores: &mut Stores,
    (square, flat): (Mesh<[f32; 3]>, Shader<[f32; 3], Vec4>),
    put: impl FnOnce(&mut Stores, &mut Draws, Mat4),
) -> [[u8; 4]; 2] {
    let place = |x: f32| Mat4::from_translation(Vec3::new(x, 0.5, 0.0));
    let mut draws = Draws::default();
    draws.draw_scene();
    draws.push(square, flat, place(-0.5), Vec4::new(0.5, 0.5, 0.5, 1.0));
    put(stores, &mut draws, place(0.5));
    let viewport = filling([MISFIT_SIDE; 2]);
    settle(renderer, stores, viewport, Viewpoint::default(), &draws);
    let frame = frame_pixels(renderer);
    [[16, 16], [48, 16]].map(|at| pixel_at(&frame, MISFIT_SIDE, at))
}

/// A frame's draw of parts this renderer doesn't hold, or that don't fit each other, draws nothing.
///
/// Each is what a world's text could hold: a mesh or shader past those handed out, a mesh of
/// another vertex type than its shader's, or parameters of another size than its shader takes. A
/// square beside it draws as ever. That square is a mesh of its own, because a run that doesn't fit
/// leaves out each of its draws.
pub(crate) fn frame_draws_that_dont_fit_draw_nothing() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let (square, other) = (square(&mut stores.meshes), square(&mut stores.meshes));
    let wide = (stores.meshes)
        .add("wide square", &[[0.0f32; 5]; 4], &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let red = MeshDraw::new(other, flat, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let (mesh, shader, opaque, culls, params) = red.parts();
    let (past, wide) = (4_000_000_000, wide.index());
    let cases = [
        ("a mesh past the meshes", past, shader, params),
        ("a shader past the shaders", mesh, past, params),
        ("a mesh of another vertex type", wide, shader, params),
        ("parameters of another size", mesh, shader, &params[..4]),
    ];
    for (what, mesh, shader, params) in cases {
        let draw = MeshDraw::from_parts(mesh, shader, opaque, culls, params).expect("parts");
        let put = |_: &mut Stores, draws: &mut Draws, at| draws.push_draw(at, &draw, 1);
        let shown = misfit_draws(&mut renderer, &mut stores, (square, flat), put);
        let gray = [188, 188, 188, 255];
        assert!(
            close(shown[0], gray) && close(shown[1], CLEARED),
            "{what}: {shown:?}"
        );
    }
    shut_down(renderer);
}

/// A scene's instance whose parts don't fit each other draws nothing.
///
/// One is a mesh of another vertex type than its shader's. The other names a shader taking more
/// parameters than an instance holds ([`MeshDraw::MAX_PARAMS`]). A square beside it draws as ever.
pub(crate) fn scene_instances_that_dont_fit_draw_nothing() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let wide = (stores.meshes)
        .add("wide square", &[[0.0f32; 5]; 4], &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let red = MeshDraw::new(square, flat, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let (_, flat_index, opaque, culls, params) = red.parts();
    (stores.shaders)
        .add::<[f32; 3], [Vec4; 5]>("wide params", &shader("wide_params.slang"), Blend::Opaque)
        .expect("a shader");
    // The last added, which no `MeshDraw` can hold.
    let wide_params = stores.shaders.count() - 1;
    let cases = [
        ("a mesh of another vertex type", wide.index(), flat_index),
        ("a shader of wide parameters", square.index(), wide_params),
    ];
    for (what, mesh, shader) in cases {
        let draw = MeshDraw::from_parts(mesh, shader, opaque, culls, params).expect("parts");
        let put = |stores: &mut Stores, _: &mut Draws, at| {
            stores.scene.clear();
            stores.scene.set(0, at, &draw, 1);
        };
        let shown = misfit_draws(&mut renderer, &mut stores, (square, flat), put);
        let gray = [188, 188, 188, 255];
        assert!(
            close(shown[0], gray) && close(shown[1], CLEARED),
            "{what}: {shown:?}"
        );
    }
    shut_down(renderer);
}

/// A game's draw whose parameters name a texture and a sampler past the bindless set samples the
/// white texture through `LinearClamp`, slot 0 of each.
///
/// It's what a world's text could hold: [`MeshDraw::check`] passes it, because a game's shader's
/// parameters are its own. The engine bounds the shader's indices into the set, where a read past
/// it could lose the device. The draws are through a shader of unsigned indices and one of signed,
/// where `u32::MAX` is -1. Sampler 10 is one past the comparison sampler. A square beside each
/// draws as ever.
pub(crate) fn indices_past_the_bindless_set_read_its_first_slot() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let corners = [
        [-0.5, -0.5, 0.0, 0.0, 1.0],
        [0.5, -0.5, 0.0, 1.0, 1.0],
        [0.5, 0.5, 0.0, 1.0, 0.0],
        [-0.5, 0.5, 0.0, 0.0, 0.0],
    ];
    let textured_square = (stores.meshes)
        .add("textured square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    for file in ["textured.slang", "signed_indices.slang"] {
        let textured = (stores.shaders)
            .add::<[f32; 5], [u32; 2]>(file, &shader(file), Blend::Opaque)
            .expect("a shader");
        for (texture, sampler) in [(u32::MAX, 10), (65_536, u32::MAX)] {
            let draw = MeshDraw::new(textured_square, textured, [texture, sampler]);
            draw.check(&stores.shaders, 0).expect("a game's draw");
            let put = |_: &mut Stores, draws: &mut Draws, at| draws.push_draw(at, &draw, 1);
            let shown = misfit_draws(&mut renderer, &mut stores, (square, flat), put);
            let (gray, white) = ([188, 188, 188, 255], [255; 4]);
            assert!(
                close(shown[0], gray) && close(shown[1], white),
                "{file}, texture {texture} and sampler {sampler}: {shown:?}"
            );
        }
    }
    shut_down(renderer);
}

/// What `level.slang` takes with each draw.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Level {
    texture: Texture,
    sampler: u32,
    level: f32,
}

/// Every mip level of two textures against their reference.
///
/// - The first texture is alpha-weighted. Its quadrants are checkered at 1, 2, 4 and 8 texels, and
///   each level evens out one more. Its green and clear quadrant blends to half-transparent green,
///   with none of the clear's color.
/// - The second texture, 5 by 3, has odd sides, so its levels take parts of three texels.
///
/// Validation can't see a level left unfilled, because the bindless set samples unchecked.
/// Validation can't see a level filled from the wrong bytes either. Both faults show here.
pub(crate) fn mipmaps_match_their_reference(path: UploadPath) {
    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(path));
    let mut stores = Stores::default();
    // A unit a pixel, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let leveled = (stores.shaders)
        .add::<[f32; 5], Level>("level", &shader("level.slang"), Blend::Alpha)
        .expect("a shader");
    let corners = [
        [-32.0, -32.0, 0.0, 0.0, 1.0],
        [32.0, -32.0, 0.0, 1.0, 1.0],
        [32.0, 32.0, 0.0, 1.0, 0.0],
        [-32.0, 32.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    // sRGB.
    let checkers: Vec<u8> = (0..64 * 64)
        .flat_map(|i| {
            let (x, y) = (i % 64, i / 64);
            let (cell, colors) = match (x < 32, y < 32) {
                (true, true) => (1, [[255, 255, 255, 255], [0, 0, 0, 255]]),
                (false, true) => (2, [[230, 40, 40, 255], [40, 60, 230, 255]]),
                (true, false) => (4, [[40, 200, 60, 255], [255, 0, 255, 0]]),
                (false, false) => (8, [[250, 210, 40, 255], [40, 40, 40, 255]]),
            };
            colors[(x / cell + y / cell) % 2]
        })
        .collect();
    let checkers = (stores.textures)
        .add("checkers", [64, 64], &checkers, Mipmaps::AlphaWeighted)
        .expect("a texture");
    let odd: Vec<u8> = (0..15u32)
        .flat_map(|i| [i * 17, 255 - i * 13, i * 71 % 256, 255].map(|c| c as u8))
        .collect();
    let odd = (stores.textures)
        .add("odd", [5, 3], &odd, Mipmaps::Averaged)
        .expect("a texture");
    let mut draws = Draws::default();
    let levels = (0..7)
        .map(|level| (checkers, level))
        .chain((0..3).map(|level| (odd, level)));
    for (i, (texture, level)) in levels.enumerate() {
        let x = i as f32 * 64.0 + 32.0 - WIDTH as f32 / 2.0;
        let level = Level {
            texture,
            sampler: Sampler::NearestClamp.index(),
            level: level as f32,
        };
        draws.push(
            square,
            leveled,
            Mat4::from_translation(Vec3::new(x, 0.0, 0.0)),
            level,
        );
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "mipmaps", WIDTH, HEIGHT);
}

/// Plates lit as in [`shadows_fall_where_their_casters_put_them`], each culled or kept by view.
///
/// - One plate is in view.
/// - One is past the side, kept by the cascades for its shadow.
/// - One is 200 units off, culled by both.
/// - One is across the other side.
///
/// A square whose sphere is 10 units off its origin draws. GPU counts leave out the culled.
pub(crate) fn culling_keeps_what_each_view_sees() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let corners = |offset: f32| {
        let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
            position: Vec3::new(x + offset, y, 0.0),
            uv: Vec2::from(uv),
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        };
        [
            corner([-0.5, -0.5], [0.0, 1.0]),
            corner([0.5, -0.5], [1.0, 1.0]),
            corner([0.5, 0.5], [1.0, 0.0]),
            corner([-0.5, 0.5], [0.0, 0.0]),
        ]
    };
    let indices = [0, 1, 2, 2, 3, 0];
    let floor = model_square(&mut stores.meshes);
    let plate = add_model(&mut stores.meshes, "plate", &corners(0.0), &indices);
    let away = add_model(&mut stores.meshes, "away", &corners(10.0), &indices);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let red = Material {
        base_color: Vec4::new(1.0, 0.0, 0.0, 1.0),
        ..white
    };
    let mut draw = |mesh, material: &Material| {
        let material = stores.materials.add(material);
        MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
    };
    let (floor, white_plate, red_plate, away) = (
        draw(floor, &white),
        draw(plate, &white),
        draw(plate, &red),
        draw(away, &red),
    );
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(-2.0, 2.0, -2.0)), &white_plate, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(-4.75, 2.0, 1.0)), &white_plate, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(200.0, 2.0, 0.0)), &white_plate, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(4.25, 2.0, 3.0)), &red_plate, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(-10.0, 1.0, 2.5)), &away, 0);
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let drawn = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The floor, the plates in view and across its side (one run), and the square.
    let kept = DrawCounts {
        draws: 3,
        instances: 4,
        triangles: 8,
    };
    assert_eq!(drawn, kept);
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| {
        pixel_at(
            &frame,
            SIZE,
            [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32],
        )
    };
    let floor = at(2.0, -3.0);
    assert!(floor[0] > 100 && floor[0] == floor[2], "{floor:?}");
    let dark = [0, 0, 0, 255];
    let shadows = [
        ((-1.0, -2.0), "the plate's in the view"),
        ((-3.6, 1.0), "the plate's past it"),
    ];
    for ((x, z), what) in shadows {
        let found = at(x, z);
        assert!(
            close(found, dark),
            "{what} shadow at ({x}, {z}) is {found:?}"
        );
    }
    for ((x, z), what) in [
        ((3.9, 3.0), "the plate across the side"),
        ((0.0, 2.5), "the square"),
    ] {
        let found = at(x, z);
        assert!(
            found[0] > 100 && found[1] < 40 && found[2] < 40,
            "{what} at ({x}, {z}) is {found:?}, not red"
        );
    }
}

/// [`culling_keeps_what_each_view_sees`]'s draws, held by the renderer's scene, draw, cull and
/// count bit for bit as pushed.
///
/// Over two frames, they move, remove and add a plate.
pub(crate) fn the_scene_draws_as_draws_do() {
    const SIZE: u32 = 128;
    // Each frame's instances: slot (its ID less 1), x and z. The floor's slot is 9.
    let frames: [&[(u32, f32, f32)]; 2] = [
        &[
            (0, -2.0, -2.0),
            (1, -4.75, 1.0),
            (2, 200.0, 0.0),
            (3, 4.25, 3.0),
        ],
        &[
            (0, -1.0, -2.0),
            (2, 200.0, 0.0),
            (3, 4.25, 3.0),
            (5, 1.0, 1.5),
        ],
    ];
    let render = |through_scene: bool| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let floor = model_square(&mut stores.meshes);
        let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
            position: Vec3::new(x, y, 0.0),
            uv: Vec2::from(uv),
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        };
        let corners = [
            corner([-0.5, -0.5], [0.0, 1.0]),
            corner([0.5, -0.5], [1.0, 1.0]),
            corner([0.5, 0.5], [1.0, 0.0]),
            corner([-0.5, 0.5], [0.0, 0.0]),
        ];
        let plate = add_model(&mut stores.meshes, "plate", &corners, &[0, 1, 2, 2, 3, 0]);
        let white = Material {
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        };
        let red = Material {
            base_color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            ..white
        };
        let mut draw = |mesh, material: &Material| {
            let material = stores.materials.add(material);
            MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
        };
        let (floor, white_plate, red_plate) =
            (draw(floor, &white), draw(plate, &white), draw(plate, &red));
        let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
        let viewport = filling([SIZE, SIZE]);
        stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
        let mut drawn = Vec::new();
        for (i, placed) in frames.iter().enumerate() {
            let mut instances = vec![(9, facing_up(20.0, Vec3::ZERO), floor)];
            for &(slot, x, z) in placed.iter() {
                let draw = if slot == 3 { red_plate } else { white_plate };
                instances.push((slot, facing_up(1.0, Vec3::new(x, 2.0, z)), draw));
            }
            let mut draws = Draws::default();
            if through_scene {
                draws.draw_scene();
                if i == 1 {
                    stores.scene.remove(1);
                }
                for &(slot, at, draw) in &instances {
                    stores.scene.set(slot, at, &draw, u64::from(slot) + 1);
                }
            } else {
                for &(slot, at, draw) in &instances {
                    draws.push_draw(at, &draw, u64::from(slot) + 1);
                }
            }
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            let counts = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            drawn.push((counts, frame_pixels(&mut renderer)));
        }
        shut_down(renderer);
        drawn
    };
    let (scene, draws) = (render(true), render(false));
    for (i, ((scene_counts, scene), (draws_counts, draws))) in scene.iter().zip(&draws).enumerate()
    {
        assert_eq!(scene_counts, draws_counts, "frame {i}'s counts");
        assert!(scene == draws, "frame {i}'s pixels differ");
    }
}

/// A frame culls at most 2^19 instances, and 68 MiB of them a view, the scene's runs first. Each
/// cap is warned of once. The culling's buffers stay sized for what it culls.
///
/// A green square of the scene is culled. A run of the draws then passes the budget: a gray square
/// and squares out of view. It draws unculled, after what's culled. Then a run of 2^16 draws, of
/// 1 KiB of parameters each, passes the budget's bytes, and draws likewise.
///
/// A scene past the budget is left to the budget's unit test: its first write would copy 2^19
/// records, which validation checks pairwise for minutes.
pub(crate) fn culling_past_its_budget_draws_unculled(log: &Path) {
    const MOST_CULLED: usize = 1 << 19;
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let huge = (stores.shaders)
        .add::<[f32; 3], [Vec4; 64]>("huge params", &shader("huge_params.slang"), Blend::Opaque)
        .expect("a shader");
    let [green_square, gray_square] = [(); 2].map(|()| square(&mut stores.meshes));
    let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let green = MeshDraw::new(green_square, flat, Vec4::new(0.0, 1.0, 0.0, 1.0));
    stores.scene.set(0, place(-0.5, -0.5), &green, 1);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let mut huge_params = [Vec4::ZERO; 64];
    huge_params[0] = gray;
    let warned = || logged(log, codes::RENDERER_TOO_MANY_DRAWS);
    let before = warned();
    for (caps, wide) in [false, true].into_iter().enumerate() {
        let mut draws = Draws::default();
        draws.draw_scene();
        let count = if wide { 1 << 16 } else { MOST_CULLED };
        for i in 0..count {
            let at = match i {
                0 => place(-0.5, 0.5),
                _ => place(1000.0 + i as f32, 0.0),
            };
            match wide {
                true => draws.push(gray_square, huge, at, huge_params),
                false => draws.push(gray_square, flat, at, gray),
            }
        }
        let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let frame = frame_pixels(&mut renderer);
        let shown = [[16, 16], [48, 16], [16, 48]].map(|at| pixel_at(&frame, MISFIT_SIDE, at));
        let expected = [[188, 188, 188, 255], CLEARED, [0, 255, 0, 255]];
        let alike = shown
            .iter()
            .zip(expected)
            .all(|(&pixel, want)| close(pixel, want));
        assert!(alike, "gray, nothing and green: {shown:?}");
        // Culled, either run would take its frame's buffers past 400 MB.
        let bytes = renderer.transient_bytes();
        assert!(bytes < 16 << 20, "frame buffers of {bytes} bytes");
        assert_eq!(warned() - before, caps + 1, "each cap warned of once");
    }
    shut_down(renderer);
}

/// A frame's draws past the bytes of parameters they keep draw up to them, warned of once.
///
/// 2^17 blending draws of 1 KiB of parameters each fill the 128 MiB: a gray square first, then
/// squares out of view. A red square past them doesn't show, and the frame renders.
pub(crate) fn draws_past_the_cap_of_parameters_draw_up_to_it(log: &Path) {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let huge = (stores.shaders)
        .add::<[f32; 3], [Vec4; 64]>("huge params", &shader("huge_params.slang"), Blend::Alpha)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let colored = |color| {
        let mut params = [Vec4::ZERO; 64];
        params[0] = color;
        params
    };
    let (gray, red) = (Vec4::new(0.5, 0.5, 0.5, 1.0), Vec4::new(1.0, 0.0, 0.0, 1.0));
    let fit = gg_renderer::MAX_PARAM_BYTES / size_of::<[Vec4; 64]>();
    let mut draws = Draws::default();
    draws.push(square, huge, place(-0.5, 0.5), colored(gray));
    for i in 1..fit {
        draws.push(square, huge, place(1000.0 + i as f32, 0.0), colored(gray));
    }
    draws.push(square, huge, place(0.5, 0.5), colored(red));
    assert_eq!((draws.len(), draws.dropped()), (fit, 1));
    let warned = || {
        let log = fs::read_to_string(log).expect("the JSON log");
        let cap = "\"cap\":\"bytes of draws' parameters\"";
        log.matches(cap).count()
    };
    let before = warned();
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    let shown = [[16, 16], [48, 16]].map(|at| pixel_at(&frame, MISFIT_SIDE, at));
    let gray = [188, 188, 188, 255];
    assert!(
        close(shown[0], gray) && close(shown[1], CLEARED),
        "gray, and no red: {shown:?}"
    );
    assert_eq!(warned() - before, 1, "warned once");
    shut_down(renderer);
}

/// A frame of more lights than the renderer keeps shades by the sun and the nearest, warned of
/// once.
///
/// A white square faces a green sun and a red light just in front of it. 40,000 blue lights far
/// off come before the red one, and the sun comes last. All of them would take the lights'
/// clusters past the device's buffer limit, here lowered to 16 MiB. The lights' unit tests check
/// the order they're kept in.
pub(crate) fn lights_past_the_cap_keep_the_sun_and_the_nearest(log: &Path) {
    const SIZE: u32 = 32;
    let mut renderer = renderer(SIZE, SIZE);
    renderer.limit_buffers(16 << 20);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let white = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(Mat4::from_scale(Vec3::splat(4.0)), &white, 0);
    let point = |position, color| RenderLight {
        kind: RenderLightKind::Point,
        position,
        direction: Vec3::NEG_Z,
        color,
        range: Some(0.5),
        shadow_distance: None,
        size: 0.0,
    };
    let far = (0..40_000).map(|i| point(Vec3::new(1000.0 + i as f32, 0.0, 0.0), Vec3::Z));
    let red = RenderLight {
        range: Some(5.0),
        ..point(Vec3::new(0.0, 0.0, 1.0), Vec3::new(2.0, 0.0, 0.0))
    };
    let green_sun = RenderLight {
        color: Vec3::new(0.0, 2.0, 0.0),
        ..sun(Vec3::NEG_Z, Some(20.0))
    };
    stores.lights = far.chain([red, green_sun]).collect();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 3.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let warned = || {
        let log = fs::read_to_string(log).expect("the JSON log");
        log.matches("\"cap\":\"lights\"").count()
    };
    let before = warned();
    let viewport = filling([SIZE; 2]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let [red, green, _, _] = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2; 2]);
    assert!(
        red > 100 && green > 100,
        "lit red and green: {red}, {green}"
    );
    assert_eq!(warned() - before, 1, "warned once");
    shut_down(renderer);
}

/// A frame whose buffers GPU memory has no room for is skipped, and the next that fits draws.
///
/// Memory runs out 16 MiB past what a frame of a gray square holds. A frame adding 2^19 squares
/// out of view would upload 44 MiB of them. It renders nothing, pausing 16 ms, and warns
/// `renderer.frame_skipped` once while frames go on not fitting. The square alone then draws as
/// before. A later frame that doesn't fit warns again. So does one whose scene's table would grow
/// to 52 MiB, for an instance in slot 2^17. Once that instance is removed, the square draws again.
pub(crate) fn frames_whose_buffers_dont_fit_are_skipped(log: &Path) {
    let render = render_or_skip;
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = (stores.shaders)
        .add::<[f32; 3], Vec4>("flat blended", &shader("flat_color.slang"), Blend::Alpha)
        .expect("a shader");
    let opaque = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let mut small = Draws::default();
    small.push(square, flat, place(-0.5, 0.5), gray);
    let mut large = Draws::default();
    large.push(square, flat, place(-0.5, 0.5), gray);
    for i in 1..1 << 19 {
        large.push(square, flat, place(1000.0 + i as f32, 0.0), gray);
    }
    let warned = || logged(log, codes::RENDERER_FRAME_SKIPPED);
    let before = warned();
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &small);
    let drawn = frame_pixels(&mut renderer);
    renderer.limit_memory(16 << 20);
    for _ in 0..2 {
        let start = Instant::now();
        assert!(!render(&mut renderer, &mut stores, &large), "skipped");
        assert!(start.elapsed() >= Duration::from_millis(16), "paused");
    }
    assert_eq!(warned() - before, 1, "warned once");
    assert!(render(&mut renderer, &mut stores, &small), "drawn");
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    assert!(!render(&mut renderer, &mut stores, &large), "skipped again");
    assert_eq!(warned() - before, 2, "warned again");
    assert!(render(&mut renderer, &mut stores, &small), "drawn again");
    let far = MeshDraw::new(square, opaque, gray);
    stores.scene.set(1 << 17, place(1000.0, 0.0), &far, 1);
    assert!(
        !render(&mut renderer, &mut stores, &small),
        "the scene skipped"
    );
    assert_eq!(warned() - before, 3, "the scene warned");
    stores.scene.remove(1 << 17);
    assert!(render(&mut renderer, &mut stores, &small), "drawn again");
    assert!(
        frame_pixels(&mut renderer) == drawn,
        "drawn as before again"
    );
    shut_down(renderer);
}

/// A world that drew under a memory limit draws again as before, the frame after a spike that
/// didn't fit.
///
/// Memory runs out 1 MiB past what a world of 2^16 squares holds, once both frames in flight have
/// settled. A frame of 2^19 squares is skipped. Blended, its squares would grow the frame's arena;
/// opaque, the culling's buffers first. Neither growth lets go of what the 2^16 squares drew with.
pub(crate) fn a_world_that_fit_draws_again_after_a_skipped_spike() {
    for blended in [true, false] {
        let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
        let mut stores = Stores::default();
        let shader = if blended {
            (stores.shaders)
                .add::<[f32; 3], Vec4>("flat blended", &shader("flat_color.slang"), Blend::Alpha)
                .expect("a shader")
        } else {
            flat_shader(&mut stores.shaders)
        };
        let square = square(&mut stores.meshes);
        let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
        let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
        let world = |count: u32| {
            let mut draws = Draws::default();
            draws.push(square, shader, place(-0.5, 0.5), gray);
            for i in 1..count {
                draws.push(square, shader, place(1000.0 + i as f32, 0.0), gray);
            }
            draws
        };
        let (medium, large) = (world(1 << 16), world(1 << 19));
        let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
        settle(&mut renderer, &mut stores, viewport, viewpoint, &medium);
        for _ in 0..4 {
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &medium));
        }
        let drawn = frame_pixels(&mut renderer);
        renderer.limit_memory(1 << 20);
        for i in 0..4 {
            let rendered = render_or_skip(&mut renderer, &mut stores, &medium);
            assert!(rendered, "blended {blended}: frame {i} within the limit");
        }
        let skipped = !render_or_skip(&mut renderer, &mut stores, &large);
        assert!(skipped, "blended {blended}: the spike skipped");
        let rendered = render_or_skip(&mut renderer, &mut stores, &medium);
        assert!(rendered, "blended {blended}: drawn again");
        let same = frame_pixels(&mut renderer) == drawn;
        assert!(same, "blended {blended}: drawn as before");
        shut_down(renderer);
    }
}

/// A world that fit draws again as before after two different spikes, each skipped.
///
/// The world is a gray square in scene slot 0 and 4,096 point lights far off, whose clusters take
/// 2 MiB. Memory runs out 512 KiB past it.
///
/// - Frames without the lights, of 2^19 blended squares more, are skipped. They keep the clusters.
/// - Frames with an instance in slot 8,191, which would grow the scene's table to 1.6 MiB, are
///   skipped.
///
/// Had the first spike let go of the clusters, the table would take their room, and the world
/// would find none.
pub(crate) fn a_world_that_fit_draws_again_after_two_different_spikes() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let opaque = flat_shader(&mut stores.shaders);
    let blended = (stores.shaders)
        .add::<[f32; 3], Vec4>("flat blended", &shader("flat_color.slang"), Blend::Alpha)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let instance = MeshDraw::new(square, opaque, gray);
    let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    stores.scene.set(0, place(-0.5, 0.5), &instance, 1);
    let mut world = Draws::default();
    world.draw_scene();
    let mut squares = Draws::default();
    squares.draw_scene();
    for i in 0..1 << 19 {
        squares.push(square, blended, place(1000.0 + i as f32, 0.0), gray);
    }
    let point = |i: u32| RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(1000.0 + i as f32, 0.0, 0.0),
        direction: Vec3::NEG_Z,
        color: Vec3::ONE,
        range: Some(0.5),
        shadow_distance: None,
        size: 0.0,
    };
    stores.lights = (0..4096).map(point).collect();
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &world);
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &world));
    }
    let drawn = frame_pixels(&mut renderer);
    renderer.limit_memory(512 << 10);
    let mut render =
        |stores: &mut Stores, draws: &Draws| render_or_skip(&mut renderer, stores, draws);
    for i in 0..4 {
        assert!(render(&mut stores, &world), "frame {i} within the limit");
    }
    let lights = std::mem::take(&mut stores.lights);
    for i in 0..2 {
        assert!(
            !render(&mut stores, &squares),
            "the squares' frame {i} skipped"
        );
    }
    stores.lights = lights;
    stores.scene.set(8191, place(1000.0, 0.0), &instance, 2);
    for i in 0..2 {
        assert!(
            !render(&mut stores, &world),
            "the table's frame {i} skipped"
        );
    }
    stores.scene.remove(8191);
    for i in 0..8 {
        assert!(render(&mut stores, &world), "frame {i} drawn again");
    }
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// A world draws again as before after a skipped frame grew its particle pool.
///
/// The world is a gray square and an emitter of up to 96 particles, none born. Memory runs out
/// 64 KiB past it. A frame adding an emitter of up to 2^19 particles grows the pool past that, so
/// it's skipped. Had the pool kept the name it grew under, the world would declare a new pool
/// beside the one held, which doesn't fit.
pub(crate) fn a_world_draws_again_after_a_skipped_frame_grew_its_particle_pool() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let opaque = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let at = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    let emission = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [1.0, 1.0],
        spin: [0.0; 2],
        acceleration: Vec3::ZERO,
        drag: 0.0,
        size: [0.1, 0.1],
        color: [gray, gray],
        texture: None,
        cells: [1, 1],
        additive: false,
        lit: false,
        stretch: 0.0,
        softness: 0.0,
    };
    let emitter = |id: u64, most: u32| Particles {
        id,
        fresh: false,
        most,
        now: 16.0,
        tick: 1.0 / 64.0,
        births: Births::none(at),
        bursts: Bursts::none(at),
        emission,
    };
    let place = Mat4::from_translation(Vec3::new(-0.5, 0.5, 0.0));
    let mut world = Draws::default();
    world.push(square, opaque, place, gray);
    world.push_particles(emitter(1, 96));
    let mut spike = Draws::default();
    spike.push(square, opaque, place, gray);
    spike.push_particles(emitter(1, 96));
    spike.push_particles(emitter(2, 1 << 19));
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &world);
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &world));
    }
    let drawn = frame_pixels(&mut renderer);
    renderer.limit_memory(64 << 10);
    for i in 0..4 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &world);
        assert!(rendered, "frame {i} within the limit");
    }
    let skipped = !render_or_skip(&mut renderer, &mut stores, &spike);
    assert!(skipped, "the spike skipped");
    for i in 0..16 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &world);
        assert!(rendered, "frame {i} drawn again");
    }
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// A world draws again as before after a skipped frame grew its scene's table.
///
/// The world is a scene of 8,192 instances, which fills its table. An instance in slot 8,192
/// grows the tables to 16,384 slots: 3.3 MiB of 208-byte records and 4-byte order. Memory runs
/// out 448 KiB past room for those beside the world, so the frame makes them. It's skipped,
/// because the 1.6 MiB of every record written into the new table doesn't fit beside them. Once
/// that instance is removed, the old table holds the world again, and the next 70 frames draw.
/// Had the skipped frame put the new table in place of the old, the world would need the new
/// table and every record written, which doesn't fit.
///
/// The test catches that only while the room past the new tables is short of what that world
/// would need: about 1 MiB on MoltenVK. That's all buffers, so the test assumes a driver rounds a
/// buffer's memory by at most a few KiB.
pub(crate) fn a_world_draws_again_after_a_skipped_frame_grew_its_scene_table() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, gray, _) = scene_of_one(&mut renderer, &mut stores);
    let far = |slot: u32| Mat4::from_translation(Vec3::new(1000.0 + slot as f32, 0.0, 0.0));
    // 512 a frame, so no arena grows to hold all 8,193 records at once.
    for chunk in 0..16 {
        for slot in (chunk * 512).max(1)..(chunk + 1) * 512 {
            stores
                .scene
                .set(slot, far(slot), &gray, u64::from(slot) + 1);
        }
        let rendered = render_or_skip(&mut renderer, &mut stores, &draws);
        assert!(rendered, "chunk {chunk} drawn");
    }
    // Until what the chunks let go of has gone.
    for i in 0..8 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &draws);
        assert!(rendered, "settling frame {i} drawn");
    }
    let drawn = frame_pixels(&mut renderer);
    let grown = 16_384 * (208 + 4);
    renderer.limit_memory(grown + (448 << 10));
    for i in 0..4 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &draws);
        assert!(rendered, "frame {i} within the limit");
    }
    stores.scene.set(8192, far(8192), &gray, 9000);
    let skipped = !render_or_skip(&mut renderer, &mut stores, &draws);
    assert!(skipped, "the table's frame skipped");
    stores.scene.remove(8192);
    let again = (0..70)
        .filter(|_| render_or_skip(&mut renderer, &mut stores, &draws))
        .count();
    assert_eq!(again, 70, "frames drawn again of 70");
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// A view under TAA draws again at its size after a frame at another size was skipped.
///
/// A gray square draws antialiased in a view 32 pixels across, never drawn larger. Memory runs out
/// 64 KiB past it, so a frame of the view 64 pixels across is skipped, after making TAA's history
/// at that size, as a window resized can ask. A skipped frame leaves its number to the next. Had
/// TAA kept the frame before, the next frame at 32 pixels would resolve against history made again
/// and never written, which panics.
pub(crate) fn a_taa_view_draws_again_after_a_skipped_frame_at_another_size() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, _) = settled_square(&mut renderer, &mut stores, 32);
    let frame = |renderer: &mut Renderer, stores: &mut Stores, side: u32| {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(filling([side; 2]), Viewpoint::default(), &draws)
        };
        rendered(renderer, data)
    };
    for i in 0..8 {
        assert!(frame(&mut renderer, &mut stores, 32), "frame {i} drawn");
    }
    renderer.limit_memory(64 << 10);
    let skipped = !frame(&mut renderer, &mut stores, MISFIT_SIDE);
    assert!(skipped, "the frame at {MISFIT_SIDE} pixels skipped");
    for i in 0..4 {
        let drawn = frame(&mut renderer, &mut stores, 32);
        assert!(drawn, "frame {i} back at 32 pixels drawn");
    }
    shut_down(renderer);
}

/// A view under TAA draws again after a skipped frame without antialiasing let its history go.
///
/// A gray square draws antialiased. Memory runs out 16 MiB past it. A frame without antialiasing,
/// as a server's states can ask, is skipped for an instance in scene slot 2^17, whose table would
/// take 52 MiB. That frame lets TAA's history go, and leaves its number to the next. Once the
/// instance is removed, the view antialiases again. Had TAA kept the frame before, the next frame
/// would resolve against history made again and never written, which panics.
pub(crate) fn a_taa_view_draws_again_after_a_skipped_frame_without_antialiasing() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, gray) = settled_square(&mut renderer, &mut stores, MISFIT_SIDE);
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    let frame = |renderer: &mut Renderer, stores: &mut Stores, antialiasing| {
        let data = RenderData {
            antialiasing,
            ..stores.data(viewport, viewpoint, &draws)
        };
        rendered(renderer, data)
    };
    for i in 0..8 {
        assert!(
            frame(&mut renderer, &mut stores, Antialiasing::Taa),
            "frame {i} drawn"
        );
    }
    renderer.limit_memory(16 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    stores.scene.set(1 << 17, far, &gray, 1);
    let skipped = !frame(&mut renderer, &mut stores, Antialiasing::None);
    assert!(skipped, "the frame without antialiasing skipped");
    stores.scene.remove(1 << 17);
    for i in 0..4 {
        let drawn = frame(&mut renderer, &mut stores, Antialiasing::Taa);
        assert!(drawn, "frame {i} antialiased again drawn");
    }
    shut_down(renderer);
}

/// Frames skipped before they begin free what they let go of.
///
/// Memory runs out 16 MiB past what a frame of a gray square holds. An instance in scene slot 2^17
/// would grow the scene's table to 52 MiB, so 60 frames are skipped before they begin. Under TAA,
/// each sizes the view anew, from 32 to 63 pixels across, which lets go of TAA's history. The
/// memory held stays within 1 MiB of the first skipped frame's. Holding each history took about
/// 11 MB more.
pub(crate) fn skipped_frames_free_what_they_let_go_of() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let mut draws = Draws::default();
    draws.push(square, flat, Mat4::IDENTITY, gray);
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    renderer.limit_memory(16 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    let instance = MeshDraw::new(square, flat, gray);
    stores.scene.set(1 << 17, far, &instance, 1);
    let mut held = Vec::new();
    for i in 0..60 {
        let side = 32 + i % 32;
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(filling([side; 2]), viewpoint, &draws)
        };
        assert!(!rendered(&mut renderer, data), "frame {i} skipped");
        held.push(renderer.memory_budget().allocated);
    }
    let (first, most) = (held[0], held.iter().max().copied().unwrap_or(0));
    assert!(
        most < first + (1 << 20),
        "{first} bytes held after the first skipped frame, {most} at most after"
    );
    shut_down(renderer);
}

/// Frames skipped past [`Settings::most_skipped`] in a row end the renderer with
/// `gpu.out_of_memory`, and a frame that draws starts the count again.
///
/// The limit is 3. Memory runs out 16 MiB past what a frame of a gray square holds, and an instance
/// in scene slot 2^17 would grow the scene's table to 52 MiB. 3 frames are skipped, the square
/// draws once that instance is removed, and 3 more are skipped. The next frame fails, and so does
/// the one after it, as a renderer that failed does.
pub(crate) fn frames_skipped_past_the_limit_end_the_renderer() {
    const MOST: u32 = 3;
    let settings = Settings {
        most_skipped: Some(MOST),
        ..settings(None)
    };
    let instance = harness::instance();
    let mut renderer =
        Renderer::headless_on(&instance, &settings, MISFIT_SIDE, MISFIT_SIDE).expect("a renderer");
    let mut stores = Stores::default();
    let (draws, gray) = settled_square(&mut renderer, &mut stores, MISFIT_SIDE);
    renderer.limit_memory(16 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    for run in 0..2 {
        stores.scene.set(1 << 17, far, &gray, 1);
        for i in 0..MOST {
            let drawn = render_or_skip(&mut renderer, &mut stores, &draws);
            assert!(!drawn, "run {run}'s frame {i} skipped");
        }
        if run == 0 {
            stores.scene.remove(1 << 17);
            assert!(render_or_skip(&mut renderer, &mut stores, &draws), "drawn");
        }
    }
    for code in [gg_gpu::codes::GPU_OUT_OF_MEMORY, codes::RENDERER_FAILED] {
        let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
        let data = stores.data(viewport, viewpoint, &draws);
        let error = renderer.render(data).expect_err(code.as_str());
        assert_eq!(error.code(), code, "{error:#}");
    }
    shut_down(renderer);
}

/// A scene whose records table grows, but whose order's table memory has no room for, keeps its
/// old tables and holds nothing it made.
///
/// A scene of an instance in slot 0 has tables of 1,024 slots. 1,025 instances would grow the
/// records table to 2,048 slots of 208 bytes, and the order's to 8 KiB. Memory runs out 4 KiB past
/// the records table, so the frame is skipped as the order's table fails. Once memory has room,
/// the scene draws as before.
pub(crate) fn a_scene_whose_tables_grow_halfway_holds_nothing_it_made() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, gray, drawn) = scene_of_one(&mut renderer, &mut stores);
    // Until what streaming let go of, such as its staging, has gone.
    for _ in 0..4 {
        assert!(
            render_or_skip(&mut renderer, &mut stores, &draws),
            "settled"
        );
    }
    let held = renderer.memory_budget().allocated;
    renderer.limit_memory(2048 * 208 + (4 << 10));
    for slot in 1..=1024 {
        let far = Mat4::from_translation(Vec3::new(1000.0 + slot as f32, 0.0, 0.0));
        stores.scene.set(slot, far, &gray, u64::from(slot) + 1);
    }
    assert!(
        !render_or_skip(&mut renderer, &mut stores, &draws),
        "skipped"
    );
    let allocated = renderer.memory_budget().allocated;
    assert!(
        allocated <= held,
        "{held} bytes held before, {allocated} after"
    );
    renderer.limit_memory(u64::MAX);
    assert!(render_or_skip(&mut renderer, &mut stores, &draws), "drawn");
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// A scene that empties its last slot needs a table only up to the slot held before it.
///
/// Memory runs out 16 MiB past what a scene of an instance in slot 0 holds. An instance in slot
/// 2^17 would grow the scene's table to 52 MiB, so its frame is skipped. Once it's removed, the
/// scene draws as before.
pub(crate) fn a_scene_that_empties_its_last_slot_draws_again() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, gray, drawn) = scene_of_one(&mut renderer, &mut stores);
    renderer.limit_memory(16 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    stores.scene.set(1 << 17, far, &gray, 2);
    assert!(
        !render_or_skip(&mut renderer, &mut stores, &draws),
        "skipped"
    );
    stores.scene.remove(1 << 17);
    for i in 0..4 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &draws);
        assert!(rendered, "frame {i} drawn again");
    }
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// Records waiting to be written hold no room once their slots empty, and a table made anew
/// writes only the slots that hold instances.
///
/// - The scene's table holds 2^18 slots, and memory runs out 16 MiB past it. A frame of 2^17
///   instances more is skipped. Once they're removed, their 26 MiB of records go unwritten, and
///   the scene draws as before.
/// - Memory runs out 60 MiB past a scene of an instance in slot 0. An instance in slot 2^17 grows
///   the table to 52 MiB. The frame writes the two instances' records, not 26 MiB for every slot,
///   so it draws. Once that instance is removed, the scene draws as before.
pub(crate) fn records_of_emptied_slots_hold_no_room() {
    const FAR: u32 = 1 << 17;
    let far = |slot: u32| Mat4::from_translation(Vec3::new(1000.0 + slot as f32, 0.0, 0.0));
    for many in [true, false] {
        let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
        let mut stores = Stores::default();
        let (draws, gray, drawn) = scene_of_one(&mut renderer, &mut stores);
        let render =
            |renderer: &mut Renderer, stores: &mut Stores| render_or_skip(renderer, stores, &draws);
        if many {
            stores.scene.set(FAR, far(FAR), &gray, 2);
            assert!(render(&mut renderer, &mut stores), "the table grown");
            stores.scene.remove(FAR);
            assert!(render(&mut renderer, &mut stores), "the instance gone");
            renderer.limit_memory(16 << 20);
            for slot in 1..=FAR {
                stores
                    .scene
                    .set(slot, far(slot), &gray, u64::from(slot) + 1);
            }
            let skipped = !render(&mut renderer, &mut stores);
            assert!(skipped, "2^17 instances skipped");
            for slot in 1..=FAR {
                stores.scene.remove(slot);
            }
        } else {
            renderer.limit_memory(60 << 20);
            stores.scene.set(FAR, far(FAR), &gray, 2);
            let rendered = render(&mut renderer, &mut stores);
            assert!(rendered, "the table grown, and two records written");
            stores.scene.remove(FAR);
        }
        for i in 0..4 {
            let rendered = render(&mut renderer, &mut stores);
            assert!(rendered, "many {many}: frame {i} drawn again");
        }
        let same = frame_pixels(&mut renderer) == drawn;
        assert!(same, "many {many}: drawn as before");
        shut_down(renderer);
    }
}

/// A scene of a gray square in slot 0, settled in a [`MISFIT_SIDE`] square: draws showing the
/// scene, the square's draw, and the frame's pixels.
fn scene_of_one(renderer: &mut Renderer, stores: &mut Stores) -> (Draws, MeshDraw, Vec<u8>) {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = MeshDraw::new(square, flat, Vec4::new(0.5, 0.5, 0.5, 1.0));
    let mut draws = Draws::default();
    draws.draw_scene();
    let place = Mat4::from_translation(Vec3::new(-0.5, 0.5, 0.0));
    stores.scene.set(0, place, &gray, 1);
    let viewport = filling([MISFIT_SIDE; 2]);
    settle(renderer, stores, viewport, Viewpoint::default(), &draws);
    (draws, gray, frame_pixels(renderer))
}

/// Renders a frame of `draws` into a [`MISFIT_SIDE`] square, or none: `false` if it was skipped.
fn render_or_skip(renderer: &mut Renderer, stores: &mut Stores, draws: &Draws) -> bool {
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    rendered(renderer, stores.data(viewport, viewpoint, draws))
}

/// Renders a frame of `data` without UI, or none: `false` if it was skipped.
fn rendered(renderer: &mut Renderer, data: RenderData<'_>) -> bool {
    renderer.render(data).expect("a frame or none")
}

/// A mesh whose buffer would pass the device's buffer limit, here lowered to 4 MiB, never draws.
///
/// It's refused once for good, warned `renderer.mesh_too_large`, rather than tried again each
/// frame. So the queue empties, and a square beside it draws as ever.
pub(crate) fn meshes_past_the_buffer_limit_are_refused_for_good(log: &Path) {
    const LIMIT: u64 = 4 << 20;
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    renderer.limit_buffers(LIMIT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // A square's corners, then unused ones enough to pass the limit.
    let mut corners = vec![[0.0f32; 3]; (LIMIT / 12) as usize + 1];
    corners[..4].copy_from_slice(&[
        [-0.5, -0.5, 0.0],
        [0.5, -0.5, 0.0],
        [0.5, 0.5, 0.0],
        [-0.5, 0.5, 0.0],
    ]);
    let large = (stores.meshes)
        .add("large square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let warned = || logged(log, codes::RENDERER_MESH_TOO_LARGE);
    let before = warned();
    let red = Vec4::new(1.0, 0.0, 0.0, 1.0);
    let put = |_: &mut Stores, draws: &mut Draws, at| draws.push(large, flat, at, red);
    let shown = misfit_draws(&mut renderer, &mut stores, (square, flat), put);
    let gray = [188, 188, 188, 255];
    assert!(
        close(shown[0], gray) && close(shown[1], CLEARED),
        "{shown:?}"
    );
    assert_eq!(warned() - before, 1, "warned once");
    shut_down(renderer);
}

/// A never-culled wall hides a plate behind it from the depth pyramid.
///
/// Plates beside the wall, half behind it and in front of it draw. The frame the wall goes draws
/// like a renderer that never saw the wall. Once the wall is back, the plate is hidden and
/// uncounted again.
pub(crate) fn occlusion_culling_draws_what_shows() {
    occlusion_culled(false);
}

/// As [`occlusion_culling_draws_what_shows`] with ambient occlusion: two depth-only passes, then a
/// shaded draw without a visibility buffer.
pub(crate) fn occlusion_culling_draws_what_shows_with_ambient_occlusion() {
    occlusion_culled(true);
}

/// The frames of [`occlusion_culling_draws_what_shows`], under a sky of 0.5 every way, with
/// ambient occlusion, if `occluded`.
fn occlusion_culled(occluded: bool) {
    const SIZE: u32 = 128;
    let viewport = filling([SIZE, SIZE]);
    // 5 in front of the origin, seeing a sixth of a turn across. That gives 22 pixels a unit at
    // z = 0, the wall's, and 14 at z = -3, the plates'.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    // What a renderer draws with, and the frames with the wall and without.
    let made = || {
        let mut stores = Stores::default();
        if occluded {
            let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
            stores.sky = Some(SkyImage {
                texture: sky,
                luminance: 1.0,
                rotation: 0.0,
            });
            stores.ambient_occlusion = Some(AmbientOcclusion::default());
        }
        let flat = flat_shader(&mut stores.shaders);
        let wall = square(&mut stores.meshes);
        let corners = [
            [-0.5, -0.5, 0.0],
            [0.5, -0.5, 0.0],
            [0.5, 0.5, 0.0],
            [-0.5, 0.5, 0.0],
        ];
        let whole = Lod {
            start: 0,
            count: 6,
            error: 0.0,
        };
        let sphere = Lods {
            levels: vec![whole],
            center: Vec3::ZERO,
            // Half the square's diagonal, to its corners.
            radius: std::f32::consts::FRAC_1_SQRT_2,
        };
        let plate = (stores.meshes)
            .add_lods("plate", &corners, &[0, 1, 2, 2, 3, 0], sphere)
            .expect("a mesh");
        let scene = |walled: bool| {
            let mut draws = Draws::default();
            if walled {
                // From past the view's left edge to 0.5 along X, and past its bottom and top.
                let across = Mat4::from_scale_rotation_translation(
                    Vec3::new(4.0, 6.0, 1.0),
                    Quat::IDENTITY,
                    Vec3::new(-1.5, 0.0, 0.0),
                );
                draws.push(wall, flat, across, Vec4::new(0.5, 0.5, 0.5, 1.0));
            }
            // Behind the wall; beside it; half behind its edge (the camera's line past x 0.5 at
            // z = 0 meets z = -3 at x 0.8); and in front.
            for (x, z, color) in [
                (-2.0, -3.0, Vec4::new(0.8, 0.1, 0.1, 1.0)),
                (2.5, -3.0, Vec4::new(0.1, 0.7, 0.1, 1.0)),
                (0.8, -3.0, Vec4::new(0.1, 0.2, 0.8, 1.0)),
                (-1.5, 2.0, Vec4::new(0.8, 0.7, 0.1, 1.0)),
            ] {
                draws.push(
                    plate,
                    flat,
                    Mat4::from_translation(Vec3::new(x, 0.0, z)),
                    color,
                );
            }
            draws
        };
        (stores, scene(true), scene(false))
    };
    let (mut fresh, mut renderer) = (renderer(SIZE, SIZE), renderer(SIZE, SIZE));
    let (mut stores, walled, open) = made();
    // The first frame finds nothing shown before, so its second pass draws all. The next frame's
    // second pass finds red hidden. The frame after that draws red in neither pass.
    settle(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    let drawn = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    // The wall, and the plates of one run except the red.
    let kept = DrawCounts {
        draws: 2,
        instances: 4,
        triangles: 8,
    };
    assert_eq!(drawn, kept, "what the wall hides is drawn");
    let hidden = frame_pixels(&mut renderer);
    // The red plate's middle, and the blue one's right of the wall's edge.
    let (red, blue) = ([36, 64], [79, 64]);
    let gray = [encoded(0.5), encoded(0.5), encoded(0.5), 255];
    let found = pixel_at(&hidden, SIZE, red);
    assert!(
        close(found, gray),
        "the wall over the red plate is {found:?}"
    );
    let found = pixel_at(&hidden, SIZE, blue);
    let blue_shown = [encoded(0.1), encoded(0.2), encoded(0.8), 255];
    assert!(close(found, blue_shown), "the blue plate is {found:?}");
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &open));
    let shown = frame_pixels(&mut renderer);
    let found = pixel_at(&shown, SIZE, red);
    let red_shown = [encoded(0.8), encoded(0.1), encoded(0.1), 255];
    assert!(close(found, red_shown), "the red plate is {found:?}");
    let (mut fresh_stores, _, open) = made();
    settle(&mut fresh, &mut fresh_stores, viewport, viewpoint, &open);
    if occluded {
        // The sky shows a frame after its texture is drawable.
        render_without_ui(&mut fresh, fresh_stores.data(viewport, viewpoint, &open));
    }
    assert!(
        shown == frame_pixels(&mut fresh),
        "the frame the wall went differs from one that never saw it"
    );
    shut_down(fresh);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    let drawn = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    assert_eq!(drawn, kept, "what the wall hides once it's back is drawn");
    assert!(
        frame_pixels(&mut renderer) == hidden,
        "the wall back draws otherwise than before it went"
    );
    shut_down(renderer);
}

/// Opaque draws go first, even when blending squares are pushed before them.
///
/// So a blending square in front blends over its opaque square, and one behind is hidden.
pub(crate) fn what_blends_goes_over_what_is_opaque_behind_it_in_any_order() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // 16 pixels a unit, seeing from 2 behind the camera to 2 in front.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -2.0,
            far: 2.0,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32, z: f32| Mat4::from_translation(Vec3::new(x, 0.0, z));
    let veil = Sprite {
        color: Vec4::new(1.0, 1.0, 1.0, 0.5),
        ..Sprite::default()
    };
    let red = Vec4::new(0.8, 0.1, 0.1, 1.0);
    let mut draws = Draws::default();
    draws.push_sprite(at(-1.0, 0.5), veil);
    draws.push(square, flat, at(-1.0, 0.0), red);
    draws.push_sprite(at(1.0, -0.5), veil);
    draws.push(square, flat, at(1.0, 0.0), red);
    settle(
        &mut renderer,
        &mut stores,
        filling([SIZE, SIZE]),
        viewpoint,
        &draws,
    );
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    let veiled = [encoded(0.9), encoded(0.55), encoded(0.55), 255];
    let found = pixel_at(&frame, SIZE, [16, 32]);
    assert!(close(found, veiled), "the square in front is {found:?}");
    let opaque = [encoded(0.8), encoded(0.1), encoded(0.1), 255];
    let found = pixel_at(&frame, SIZE, [48, 32]);
    assert!(close(found, opaque), "the square behind is {found:?}");
}

/// Removing a material remaps retained scene draws and per-frame blended draws to row 0 (the
/// default white material) in the same frame and reuses the freed GPU rows once in-flight frames
/// finish without corrupting stale draws.
pub(crate) fn removed_materials_fall_back_to_default_and_reuse_rows() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    // 16 pixels a unit, seeing from -2 to +2 along X and Y.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -2.0,
            far: 2.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    let solid = |r: f32, g: f32, b: f32, alpha: AlphaMode| Material {
        base_color: Vec4::new(r, g, b, 1.0),
        alpha,
        unlit: true,
        ..Material::default()
    };
    let red_id = stores
        .materials
        .add(&solid(0.8, 0.1, 0.1, AlphaMode::Opaque));
    let blue_id = stores
        .materials
        .add(&solid(0.1, 0.2, 0.8, AlphaMode::Opaque));
    let blend_red_id = stores
        .materials
        .add(&solid(0.8, 0.1, 0.1, AlphaMode::Blend));
    let blend_blue_id = stores
        .materials
        .add(&solid(0.1, 0.2, 0.8, AlphaMode::Blend));
    let red_draw = MeshDraw::with_material(square, red_id, &stores.materials, &mut stores.shaders);
    let blue_draw =
        MeshDraw::with_material(square, blue_id, &stores.materials, &mut stores.shaders);
    let blend_red_draw =
        MeshDraw::with_material(square, blend_red_id, &stores.materials, &mut stores.shaders);
    let blend_blue_draw = MeshDraw::with_material(
        square,
        blend_blue_id,
        &stores.materials,
        &mut stores.shaders,
    );
    let top_left = Mat4::from_translation(Vec3::new(-1.0, 1.0, 0.0));
    let top_right = Mat4::from_translation(Vec3::new(1.0, 1.0, 0.0));
    let bot_left = Mat4::from_translation(Vec3::new(-1.0, -1.0, 0.0));
    let bot_right = Mat4::from_translation(Vec3::new(1.0, -1.0, 0.0));
    stores.scene.set(0, top_left, &red_draw, 1);
    stores.scene.set(1, top_right, &blue_draw, 2);
    let mut draws = Draws::default();
    draws.draw_scene();
    draws.push_draw(bot_left, &blend_red_draw, 3);
    draws.push_draw(bot_right, &blend_blue_draw, 4);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = frame_pixels(&mut renderer);
    let red_px = [encoded(0.8), encoded(0.1), encoded(0.1), 255];
    let blue_px = [encoded(0.1), encoded(0.2), encoded(0.8), 255];
    assert!(close(pixel_at(&frame, SIZE, [16, 16]), red_px));
    assert!(close(pixel_at(&frame, SIZE, [48, 16]), blue_px));
    assert!(close(pixel_at(&frame, SIZE, [16, 48]), red_px));
    assert!(close(pixel_at(&frame, SIZE, [48, 48]), blue_px));

    // Remove both red materials without touching scene slot 0 or the blended `Draws` entry: both
    // fall back to default white (row 0).
    stores.materials.remove(red_id);
    stores.materials.remove(blend_red_id);
    for _ in 0..3 {
        let data = stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    let frame = frame_pixels(&mut renderer);
    let white_px = [255, 255, 255, 255];
    let found = pixel_at(&frame, SIZE, [16, 16]);
    assert!(
        close(found, white_px),
        "removed scene material fell back to {found:?}, expected white"
    );
    let found_blend = pixel_at(&frame, SIZE, [16, 48]);
    assert!(
        close(found_blend, white_px),
        "removed blended material fell back to {found_blend:?}, expected white"
    );
    assert!(close(pixel_at(&frame, SIZE, [48, 16]), blue_px));
    assert!(close(pixel_at(&frame, SIZE, [48, 48]), blue_px));

    // Add green (opaque) and yellow (blended) after in-flight frames finished so both reuse the
    // freed rows; stale scene and blended draws stay white while the new materials draw cleanly.
    let green_id = stores
        .materials
        .add(&solid(0.1, 0.8, 0.2, AlphaMode::Opaque));
    let yellow_id = stores
        .materials
        .add(&solid(0.9, 0.8, 0.1, AlphaMode::Blend));
    let green_draw =
        MeshDraw::with_material(square, green_id, &stores.materials, &mut stores.shaders);
    let yellow_draw =
        MeshDraw::with_material(square, yellow_id, &stores.materials, &mut stores.shaders);
    stores.scene.set(1, top_right, &green_draw, 2);
    let mut reused_draws = Draws::default();
    reused_draws.draw_scene();
    reused_draws.push_draw(bot_left, &blend_red_draw, 3);
    reused_draws.push_draw(bot_right, &yellow_draw, 4);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &reused_draws,
    );
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    let green_px = [encoded(0.1), encoded(0.8), encoded(0.2), 255];
    let yellow_px = [encoded(0.9), encoded(0.8), encoded(0.1), 255];
    let stale_scene = pixel_at(&frame, SIZE, [16, 16]);
    let reused_scene = pixel_at(&frame, SIZE, [48, 16]);
    let stale_blend = pixel_at(&frame, SIZE, [16, 48]);
    let reused_blend = pixel_at(&frame, SIZE, [48, 48]);
    assert!(
        close(stale_scene, white_px),
        "stale scene slot must stay white after row reuse, got {stale_scene:?}"
    );
    assert!(
        close(reused_scene, green_px),
        "new opaque material on reused row drew {reused_scene:?}"
    );
    assert!(
        close(stale_blend, white_px),
        "stale blended draw must stay white after row reuse, got {stale_blend:?}"
    );
    assert!(
        close(reused_blend, yellow_px),
        "new blended material on reused row drew {reused_blend:?}"
    );
}

/// Removing and replacing meshlet-bearing model meshes retires and reuses `MeshletTable` ranges
/// cleanly across frames without validation errors or visual corruption.
pub(crate) fn removed_and_replaced_meshlet_meshes_reuse_table_slots() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -2.0,
            far: 2.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    let pack_square = |name: &str, scale: f32| {
        let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
            position: Vec3::new(x * scale, y * scale, 0.0),
            uv: Vec2::from(uv),
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        };
        let corners = [
            corner([-0.5, -0.5], [0.0, 1.0]),
            corner([0.5, -0.5], [1.0, 1.0]),
            corner([0.5, 0.5], [1.0, 0.0]),
            corner([-0.5, 0.5], [0.0, 0.0]),
        ];
        let mut packed =
            ModelMesh::pack(name, &corners, vec![0, 1, 2, 2, 3, 0], Vec::new()).expect("packed");
        cut_meshlets(&mut packed);
        packed
    };
    let solid = |r: f32, g: f32, b: f32| Material {
        base_color: Vec4::new(r, g, b, 1.0),
        unlit: true,
        ..Material::default()
    };
    let red_id = stores.materials.add(&solid(0.8, 0.1, 0.1));
    let green_id = stores.materials.add(&solid(0.1, 0.8, 0.2));
    let mesh_a = stores
        .meshes
        .add_model("a", &pack_square("a", 1.0))
        .expect("mesh a");
    let mesh_b = stores
        .meshes
        .add_model("b", &pack_square("b", 1.0))
        .expect("mesh b");
    let draw_a = MeshDraw::with_material(mesh_a, red_id, &stores.materials, &mut stores.shaders);
    let draw_b = MeshDraw::with_material(mesh_b, green_id, &stores.materials, &mut stores.shaders);
    stores.scene.set(
        0,
        Mat4::from_translation(Vec3::new(-1.0, 0.0, 0.0)),
        &draw_a,
        1,
    );
    stores.scene.set(
        1,
        Mat4::from_translation(Vec3::new(1.0, 0.0, 0.0)),
        &draw_b,
        2,
    );
    let mut draws = Draws::default();
    draws.draw_scene();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

    // Replace mesh A and remove mesh B, then advance past in-flight frames so their old meshlet
    // ranges are reclaimed, and add fresh mesh C reusing the table.
    stores
        .meshes
        .replace_model("a", mesh_a, &pack_square("a2", 1.2))
        .expect("replaced a");
    stores.meshes.remove(mesh_b);
    for _ in 0..4 {
        let data = stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    let mesh_c = stores
        .meshes
        .add_model("c", &pack_square("c", 1.0))
        .expect("mesh c");
    let draw_c = MeshDraw::with_material(mesh_c, green_id, &stores.materials, &mut stores.shaders);
    stores.scene.set(
        1,
        Mat4::from_translation(Vec3::new(1.0, 0.0, 0.0)),
        &draw_c,
        3,
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    let red_px = [encoded(0.8), encoded(0.1), encoded(0.1), 255];
    let green_px = [encoded(0.1), encoded(0.8), encoded(0.2), 255];
    assert!(close(pixel_at(&frame, SIZE, [16, 32]), red_px));
    assert!(close(pixel_at(&frame, SIZE, [48, 32]), green_px));
}

/// Cycling add + draw + remove textures reuses physical bindless slots across streamed, written,
/// and reserved-written textures while growing the binding-3 slot table cleanly, drawing new
/// textures across `Sprite`, `Material`, and custom game shaders, and keeping stale handles on
/// their kind-specific stand-ins (`white`, `zeros`, `flat`).
pub(crate) fn removed_textures_reuse_bindless_slots_and_keep_kind_stand_ins() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 16 pixels a unit: X in [-3, +3], Y in [-2, +2].
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -2.0,
            far: 2.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    let corners = [
        [-0.5, -0.5, 0.0, 0.0, 1.0],
        [0.5, -0.5, 0.0, 1.0, 1.0],
        [0.5, 0.5, 0.0, 1.0, 0.0],
        [-0.5, 0.5, 0.0, 0.0, 0.0],
    ];
    let quad = (stores.meshes)
        .add("textured quad", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let model_quad = model_square(&mut stores.meshes);
    let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let sample = |texture| Sampling {
        texture,
        sampler: Sampler::NearestClamp.index(),
    };

    // Three initial textures of all three kinds: Color, Data, Normal map.
    let red = [255, 0, 0, 255];
    let tilted_normal = [255, 128, 255, 255];
    let stale_color = (stores.textures)
        .add("stale color", [2, 2], red.repeat(4), Mipmaps::None)
        .expect("color texture");
    let stale_data = (stores.textures)
        .add("stale data", [2, 2], &[255u8; 16], Texels::Data)
        .expect("data texture");
    let stale_normal = (stores.textures)
        .add(
            "stale normal",
            [2, 2],
            tilted_normal.repeat(4),
            Texels::Map(Map::Normal),
        )
        .expect("normal texture");

    let mut initial = Draws::default();
    initial.push(quad, textured, at(-2.0, -1.0), sample(stale_color));
    initial.push(quad, textured, at(0.0, -1.0), sample(stale_data));
    initial.push(quad, textured, at(2.0, -1.0), sample(stale_normal));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &initial);
    let frame = frame_pixels(&mut renderer);
    let white_px = [255, 255, 255, 255];
    let mid_byte = encoded(128.0 / 255.0);
    let tilted_px = [255, mid_byte, 255, 255];
    assert!(close(pixel_at(&frame, WIDTH, [16, 48]), red));
    assert!(close(pixel_at(&frame, WIDTH, [48, 48]), white_px));
    assert!(close(pixel_at(&frame, WIDTH, [80, 48]), tilted_px));

    // Remove all three so their placed physical slots enter the free list.
    stores.textures.remove(stale_color);
    stores.textures.remove(stale_data);
    stores.textures.remove(stale_normal);
    assert_eq!(stores.textures.room(), gg_gpu::PLACED_TEXTURES - 1);

    // Churn 70 textures (streamed, written, and reserved-written) across frames so cumulative
    // handles pass `TextureSlotTable::LEAST` (64), growing the binding-3 buffer while earlier
    // frames are in flight and continuously reusing physical slots.
    let empty_draws = Draws::default();
    for round in 0..70u32 {
        let px = [(round * 3) as u8, 128, 200, 255];
        let tex = match round % 3 {
            0 => stores
                .textures
                .add("churn streamed", [2, 2], px.repeat(4), Mipmaps::None)
                .expect("streamed"),
            1 => stores
                .textures
                .add_written("churn written", [2, 2], &px.repeat(4))
                .expect("written"),
            _ => {
                let t = stores
                    .textures
                    .reserve_written("churn reserved", [2, 2], Texels::Color(Mipmaps::None))
                    .expect("reserved written");
                stores.textures.write(t, [0, 0], [2, 2], &px.repeat(4));
                t
            }
        };
        let mut d = Draws::default();
        d.push(quad, textured, at(0.0, 0.0), sample(tex));
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &d));
        stores.textures.remove(tex);
        if round % 10 == 0 {
            render_without_ui(
                &mut renderer,
                stores.data(viewport, viewpoint, &empty_draws),
            );
        }
    }
    assert!(
        stores.textures.count() > 64,
        "handle count {} should exceed initial slot table capacity",
        stores.textures.count()
    );
    assert_eq!(stores.textures.room(), gg_gpu::PLACED_TEXTURES - 1);

    // Allocate 3 fresh textures on the reused physical slots: streamed green (Sprite), written blue
    // (Material), and streamed yellow (custom game shader).
    let green = [25, 220, 50, 255];
    let blue = [30, 60, 230, 255];
    let yellow = [235, 215, 30, 255];
    let live_green = stores
        .textures
        .add("live green", [2, 2], green.repeat(4), Mipmaps::None)
        .expect("green");
    let live_blue = stores
        .textures
        .add_written("live blue", [2, 2], &blue.repeat(4))
        .expect("blue");
    let live_yellow = stores
        .textures
        .add("live yellow", [2, 2], yellow.repeat(4), Mipmaps::None)
        .expect("yellow");

    let mat_blue = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        base_color_texture: Sampled::of(live_blue),
        unlit: true,
        ..Material::default()
    });
    let blue_draw =
        MeshDraw::with_material(model_quad, mat_blue, &stores.materials, &mut stores.shaders);
    stores.scene.set(0, at(0.0, 1.0), &blue_draw, 1);

    let mut draws = Draws::default();
    draws.draw_scene();
    // Top row: Sprite (green), Material (blue via scene), Custom shader (yellow).
    draws.push_sprite(
        at(-2.0, 1.0),
        Sprite {
            texture: Some(live_green),
            sampler: Sampler::NearestClamp,
            ..Sprite::default()
        },
    );
    draws.push(quad, textured, at(2.0, 1.0), sample(live_yellow));
    // Bottom row: all three stale removed handles must stay on their kind-specific stand-ins.
    draws.push(quad, textured, at(-2.0, -1.0), sample(stale_color));
    draws.push(quad, textured, at(0.0, -1.0), sample(stale_data));
    draws.push(quad, textured, at(2.0, -1.0), sample(stale_normal));

    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = frame_pixels(&mut renderer);
    let flat_px = [mid_byte, mid_byte, 255, 255];
    assert!(
        close(pixel_at(&frame, WIDTH, [16, 16]), green),
        "reused Sprite slot drew {:?}",
        pixel_at(&frame, WIDTH, [16, 16])
    );
    assert!(
        close(pixel_at(&frame, WIDTH, [48, 16]), blue),
        "reused Material written slot drew {:?}",
        pixel_at(&frame, WIDTH, [48, 16])
    );
    assert!(
        close(pixel_at(&frame, WIDTH, [80, 16]), yellow),
        "reused custom shader slot drew {:?}",
        pixel_at(&frame, WIDTH, [80, 16])
    );
    assert!(
        close(pixel_at(&frame, WIDTH, [16, 48]), white_px),
        "stale color handle drew {:?}, expected white stand-in",
        pixel_at(&frame, WIDTH, [16, 48])
    );
    assert!(
        close(pixel_at(&frame, WIDTH, [48, 48]), CLEARED),
        "stale data handle drew {:?}, expected transparent-zero stand-in discard",
        pixel_at(&frame, WIDTH, [48, 48])
    );
    assert!(
        close(pixel_at(&frame, WIDTH, [80, 48]), flat_px),
        "stale normal handle drew {:?}, expected flat-normal stand-in {flat_px:?}",
        pixel_at(&frame, WIDTH, [80, 48])
    );

    // Same-frame remove + add_written reuse while earlier frames are in flight.
    let cyan = [20, 220, 230, 255];
    stores.textures.remove(live_blue);
    let live_cyan = stores
        .textures
        .add_written("live cyan", [2, 2], &cyan.repeat(4))
        .expect("cyan");
    let mut same_frame = Draws::default();
    same_frame.push(quad, textured, at(-1.0, 0.0), sample(live_blue));
    same_frame.push(quad, textured, at(1.0, 0.0), sample(live_cyan));
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &same_frame));
    }
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    assert!(
        close(pixel_at(&frame, WIDTH, [32, 32]), white_px),
        "same-frame removed handle drew {:?}, expected white stand-in",
        pixel_at(&frame, WIDTH, [32, 32])
    );
    assert!(
        close(pixel_at(&frame, WIDTH, [64, 32]), cyan),
        "same-frame reused written texture drew {:?}, expected cyan",
        pixel_at(&frame, WIDTH, [64, 32])
    );
}

/// Carried image resize OOM (TAA, AO, reflections), sky prefilter OOM, and `RenderData::pixels`
/// resize OOM all route through the pre-acquire skip boundary without ending the renderer, and
/// resume cleanly once room returns while preserving previously committed textures.
pub(super) fn carried_images_sky_and_pixels_oom_skip_without_ending_run() {
    // 1. Carried images (TAA + AO + reflections) resize OOM skips cleanly and preserves prior size.
    {
        let mut renderer = renderer(256, 256);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
        let mut draws = Draws::default();
        draws.push(
            square,
            flat,
            Mat4::from_translation(Vec3::new(0.0, 0.0, -2.0)),
            gray,
        );
        let viewpoint = Viewpoint {
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
            ..Viewpoint::default()
        };
        stores.atmosphere = Some(Atmosphere::EARTH);
        stores.ambient_occlusion = Some(AmbientOcclusion::default());
        stores.reflections = Some(Reflections::default());
        let frame = |renderer: &mut Renderer, stores: &mut Stores, side: u32| {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(filling([side; 2]), viewpoint, &draws)
            };
            rendered(renderer, data)
        };
        for i in 0..4 {
            assert!(frame(&mut renderer, &mut stores, 32), "settled frame {i}");
        }
        renderer.limit_memory(64 << 10);
        assert!(
            !frame(&mut renderer, &mut stores, 256),
            "256x256 carried resize should skip under 64 KiB limit"
        );
        assert!(
            frame(&mut renderer, &mut stores, 32),
            "prior 32x32 carried history stays intact and draws immediately"
        );
        renderer.limit_memory(u64::MAX);
        assert!(
            frame(&mut renderer, &mut stores, 256),
            "256x256 draws once memory frees"
        );
        shut_down(renderer);
    }

    // 2. Sky prefilter + atmosphere table allocation OOM skips cleanly and resumes when memory frees.
    {
        let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
        let mut stores = Stores::default();
        let (draws, _) = settled_square(&mut renderer, &mut stores, MISFIT_SIDE);
        let viewport = filling([MISFIT_SIDE; 2]);
        let viewpoint = Viewpoint {
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
            ..Viewpoint::default()
        };
        for _ in 0..4 {
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        }
        renderer.limit_memory(64 << 10);
        stores.atmosphere = Some(Atmosphere::EARTH);
        assert!(
            !rendered(&mut renderer, stores.data(viewport, viewpoint, &draws)),
            "atmosphere/sky prefilter allocation should skip under 64 KiB limit"
        );
        renderer.limit_memory(u64::MAX);
        assert!(
            rendered(&mut renderer, stores.data(viewport, viewpoint, &draws)),
            "atmosphere/sky prefilter draws once memory frees"
        );
        shut_down(renderer);
    }

    // 3. `RenderData::pixels` resize OOM skips cleanly and keeps the previous written pixels texture.
    {
        let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
        let mut stores = Stores::default();
        let draws = Draws::default();
        let viewport = filling([MISFIT_SIDE; 2]);
        let viewpoint = Viewpoint::default();
        let red = [220u8, 40, 40, 255];
        let green = [40u8, 220, 60, 255];
        let small_px = red.repeat(16 * 16);
        let big_px = green.repeat(512 * 512);
        let medium_px = green.repeat((MISFIT_SIDE * MISFIT_SIDE) as usize);

        for _ in 0..4 {
            let data = RenderData {
                pixels: Some(Pixels {
                    size: [16, 16],
                    bytes: Some(&small_px),
                    at: [0, 0],
                    shown: [16, 16],
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            assert!(rendered(&mut renderer, data), "settled 16x16 pixels");
        }
        let frame = frame_pixels(&mut renderer);
        assert!(close(pixel_at(&frame, MISFIT_SIDE, [8, 8]), red));

        renderer.limit_memory(64 << 10);
        let oom_resize = RenderData {
            pixels: Some(Pixels {
                size: [512, 512],
                bytes: Some(&big_px),
                at: [0, 0],
                shown: [MISFIT_SIDE; 2],
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        assert!(
            !rendered(&mut renderer, oom_resize),
            "512x512 pixels texture resize should skip under 64 KiB limit"
        );
        // Re-showing the 16x16 pixels without new bytes still works because `self.pixels` survived.
        let keep_old = RenderData {
            pixels: Some(Pixels {
                size: [16, 16],
                bytes: None,
                at: [0, 0],
                shown: [16, 16],
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        assert!(
            rendered(&mut renderer, keep_old),
            "previously committed pixels texture survived skipped resize"
        );
        let frame = frame_pixels(&mut renderer);
        assert!(close(pixel_at(&frame, MISFIT_SIDE, [8, 8]), red));

        renderer.limit_memory(u64::MAX);
        let resumed = RenderData {
            pixels: Some(Pixels {
                size: [MISFIT_SIDE; 2],
                bytes: Some(&medium_px),
                at: [0, 0],
                shown: [MISFIT_SIDE; 2],
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        assert!(rendered(&mut renderer, resumed), "resized pixels draws");
        let frame = frame_pixels(&mut renderer);
        assert!(close(pixel_at(&frame, MISFIT_SIDE, [8, 8]), green));
        shut_down(renderer);
    }
}

/// Scene and kept-sprite tables shrink back toward minimum capacity after staying under half full
/// for `TABLE_SHRINK_WINDOW` (128) consecutive frames, freeing GPU memory while keeping rendering
/// pixel-identical and supporting later re-growth.
pub(super) fn scene_and_sprite_tables_shrink_after_window_half_empty() {
    const HIGH_SLOT: u32 = 1 << 14;
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = MeshDraw::new(square, flat, Vec4::new(0.5, 0.5, 0.5, 1.0));
    let left = Mat4::from_translation(Vec3::new(-0.5, 0.0, 0.0));
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));

    let sprite = Sprite {
        color: Vec4::new(0.2, 0.7, 0.3, 1.0),
        ..Sprite::default()
    };
    let visible_pose = Pose {
        translation: Vec3::new(0.5, 0.0, 0.0),
        rotation: Quat::IDENTITY,
        scale: Vec3::splat(0.6),
    };
    let far_pose = Pose {
        translation: Vec3::new(1000.0, 0.0, 0.0),
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };
    let mut kept = KeptSprites::default();
    assert!(kept.set(0, KeptSprite::new(visible_pose, visible_pose, &sprite, 10)));
    assert!(kept.set(HIGH_SLOT, KeptSprite::new(far_pose, far_pose, &sprite, 11)));

    stores.scene.set(0, left, &gray, 1);
    stores.scene.set(HIGH_SLOT, far, &gray, 2);

    let mut big_draws = Draws::default();
    big_draws.draw_scene();
    big_draws.extend_kept_sprites(&mut stores.shaders, [0, HIGH_SLOT].into_iter());

    let mut small_draws = Draws::default();
    small_draws.draw_scene();
    small_draws.extend_kept_sprites(&mut stores.shaders, [0].into_iter());

    let viewport = filling([MISFIT_SIDE; 2]);
    let viewpoint = Viewpoint::default();
    for _ in 0..6 {
        stores.uploads.take_kept_sprites(&mut kept);
        let data = stores.data(viewport, viewpoint, &big_draws);
        render_without_ui(&mut renderer, data);
    }
    let peak_allocated = renderer.memory_budget().allocated;
    let expected = frame_pixels(&mut renderer);

    // Drop high slots from both tables and hold steady past the 128-frame shrink window.
    stores.scene.remove(HIGH_SLOT);
    for _ in 0..140 {
        stores.uploads.take_kept_sprites(&mut kept);
        let data = stores.data(viewport, viewpoint, &small_draws);
        render_without_ui(&mut renderer, data);
    }
    let shrunk_allocated = renderer.memory_budget().allocated;
    assert!(
        shrunk_allocated + (4 << 20) < peak_allocated,
        "expected scene + kept-sprite tables to shrink by > 4 MiB: peak={peak_allocated}, \
         shrunk={shrunk_allocated}"
    );
    assert!(
        frame_pixels(&mut renderer) == expected,
        "output must remain pixel-identical after table shrinking"
    );

    // Re-drawing `HIGH_SLOT` re-grows the kept-sprites table from its CPU mirror cleanly.
    for _ in 0..3 {
        stores.uploads.take_kept_sprites(&mut kept);
        let data = stores.data(viewport, viewpoint, &big_draws);
        render_without_ui(&mut renderer, data);
    }
    assert!(frame_pixels(&mut renderer) == expected);
    shut_down(renderer);
}

/// Mid-frame streaming GPU OOM pauses asset streaming with stand-ins intact instead of failing
/// the frame, and resumes streaming cleanly once memory frees.
pub(super) fn streaming_oom_defers_assets_and_resumes_when_memory_frees() {
    const SIDE: u32 = 32;
    const RED: [u8; 4] = [200, 40, 40, 255];
    const GREEN: [u8; 4] = [40, 200, 60, 255];
    let mut renderer = renderer(SIDE, SIDE);
    let mut stores = Stores::default();
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    let corners = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let quad = (stores.meshes)
        .add("quad", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let small_tex = (stores.textures)
        .add("small", [2, 2], RED.repeat(4), Mipmaps::None)
        .expect("a texture");
    let nearest = Sampler::NearestClamp.index();
    let mut warm_draws = Draws::default();
    warm_draws.push(
        quad,
        textured,
        Mat4::IDENTITY,
        Sampling {
            texture: small_tex,
            sampler: nearest,
        },
    );
    let viewport = filling([SIDE; 2]);
    let viewpoint = Viewpoint::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &warm_draws);
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &warm_draws));
    }

    // Tighten memory so a 2048x2048 texture (16 MiB) cannot allocate while frames still render.
    renderer.limit_memory(256 << 10);
    let big_tex = (stores.textures)
        .add(
            "big",
            [2048, 2048],
            GREEN.repeat(2048 * 2048),
            Mipmaps::None,
        )
        .expect("a large texture");
    let mut draws = Draws::default();
    draws.push(
        quad,
        textured,
        Mat4::IDENTITY,
        Sampling {
            texture: big_tex,
            sampler: nearest,
        },
    );
    for i in 0..4 {
        assert!(
            rendered(&mut renderer, stores.data(viewport, viewpoint, &draws)),
            "frame {i} should render with stand-in while streaming pauses on OOM"
        );
    }
    assert!(
        renderer.streaming().assets >= 1,
        "large texture should remain queued during streaming pause"
    );
    // Lift the synthetic memory cap before reading back the already-rendered offscreen image so
    // the test helper's 4 KiB readback buffer can allocate (no frame renders during readback).
    renderer.limit_memory(u64::MAX);
    let frame = frame_pixels(&mut renderer);
    assert!(
        close(pixel_at(&frame, SIDE, [SIDE / 2, SIDE / 2]), [255; 4]),
        "paused texture should show white stand-in, got {:?}",
        pixel_at(&frame, SIDE, [SIDE / 2, SIDE / 2])
    );

    // With the memory limit lifted, streaming resumes and draws the real green texture.
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    assert!(renderer.streaming().is_empty());
    let frame = frame_pixels(&mut renderer);
    assert!(
        close(pixel_at(&frame, SIDE, [SIDE / 2, SIDE / 2]), GREEN),
        "resumed texture should draw green, got {:?}",
        pixel_at(&frame, SIDE, [SIDE / 2, SIDE / 2])
    );
    shut_down(renderer);
}

/// When the world OOMs while a canvas is present, the renderer draws the canvas over black without
/// sleeping, then immediately retries and restores the world when world demand eases.
pub(super) fn world_oom_draws_canvas_without_world_and_retries_when_world_shrinks() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let blue = Vec4::new(0.1, 0.2, 0.85, 1.0);
    let red = Vec4::new(0.85, 0.1, 0.1, 1.0);
    let blue_draw = MeshDraw::new(square, flat, blue);
    // World blue square covers the left half (x in [-1, 0]).
    let left_world = Mat4::from_translation(Vec3::new(-0.5, 0.0, 0.0));
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    stores.scene.set(0, left_world, &blue_draw, 1);
    let mut draws = Draws::default();
    draws.draw_scene();

    // Canvas red sprite covers the right half (x in [32, 64], y in [0, 64] in canvas pixels).
    let mut canvas = Draws::default();
    let right_canvas = Mat4::from_translation(Vec3::new(48.0, 32.0, 0.0))
        * Mat4::from_scale(Vec3::new(32.0, 64.0, 1.0));
    canvas.push_sprite(
        right_canvas,
        Sprite {
            color: red,
            ..Sprite::default()
        },
    );

    let viewport = filling([MISFIT_SIDE; 2]);
    let viewpoint = Viewpoint::default();
    let render_both = |renderer: &mut Renderer, stores: &mut Stores| {
        let data = RenderData {
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        rendered(renderer, data)
    };
    for _ in 0..6 {
        assert!(render_both(&mut renderer, &mut stores), "warm frame");
    }
    let blue_px = [encoded(blue.x), encoded(blue.y), encoded(blue.z), 255];
    let red_px = [encoded(red.x), encoded(red.y), encoded(red.z), 255];
    let black_px = [0, 0, 0, 255];
    let warm = frame_pixels(&mut renderer);
    assert!(close(pixel_at(&warm, MISFIT_SIDE, [16, 32]), blue_px));
    assert!(close(pixel_at(&warm, MISFIT_SIDE, [48, 32]), red_px));

    // Spike scene slots past the 8 MiB limit: world OOMs while canvas fallback fits.
    renderer.limit_memory(8 << 20);
    stores.scene.set(1 << 17, far, &blue_draw, 2);
    for i in 0..3 {
        assert!(
            render_both(&mut renderer, &mut stores),
            "fallback frame {i} should render canvas without world"
        );
        let frame = frame_pixels(&mut renderer);
        assert!(
            close(pixel_at(&frame, MISFIT_SIDE, [16, 32]), black_px),
            "world half should be black during fallback, got {:?}",
            pixel_at(&frame, MISFIT_SIDE, [16, 32])
        );
        assert!(
            close(pixel_at(&frame, MISFIT_SIDE, [48, 32]), red_px),
            "canvas half should still draw red during fallback, got {:?}",
            pixel_at(&frame, MISFIT_SIDE, [48, 32])
        );
    }

    // Removing the scene spike reduces `scene_slots` -> immediate retry restores world + canvas.
    stores.scene.remove(1 << 17);
    assert!(
        render_both(&mut renderer, &mut stores),
        "world should immediately resume once scene demand eases"
    );
    let recovered = frame_pixels(&mut renderer);
    assert!(
        close(pixel_at(&recovered, MISFIT_SIDE, [16, 32]), blue_px),
        "world half should draw blue again, got {:?}",
        pixel_at(&recovered, MISFIT_SIDE, [16, 32])
    );
    assert!(
        close(pixel_at(&recovered, MISFIT_SIDE, [48, 32]), red_px),
        "canvas half should still draw red, got {:?}",
        pixel_at(&recovered, MISFIT_SIDE, [48, 32])
    );
    shut_down(renderer);
}

/// When neither the world nor its canvas fallback fits in GPU memory, consecutive skips still
/// honor [`Settings::most_skipped`] and end the renderer with `gpu.out_of_memory`.
pub(super) fn world_oom_still_ends_when_canvas_fallback_cannot_fit() {
    const MOST: u32 = 3;
    let settings = Settings {
        most_skipped: Some(MOST),
        ..settings(None)
    };
    let instance = harness::instance();
    let mut renderer =
        Renderer::headless_on(&instance, &settings, MISFIT_SIDE, MISFIT_SIDE).expect("a renderer");
    let mut stores = Stores::default();
    let (draws, gray) = settled_square(&mut renderer, &mut stores, MISFIT_SIDE);
    let mut small_canvas = Draws::default();
    small_canvas.push_sprite(
        Mat4::from_translation(Vec3::new(32.0, 32.0, 0.0)) * Mat4::from_scale(Vec3::splat(16.0)),
        Sprite::default(),
    );
    let viewport = filling([MISFIT_SIDE; 2]);
    let viewpoint = Viewpoint::default();
    for _ in 0..4 {
        let data = RenderData {
            canvas: &small_canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        assert!(rendered(&mut renderer, data), "warm frame");
    }

    // Build a huge canvas (> 32 MiB of transforms/ids/params) plus a huge scene spike under a 4 MiB
    // limit so both the world and the canvas fallback OOM.
    let mut huge_canvas = Draws::default();
    for i in 0..1 << 19 {
        huge_canvas.push_sprite(
            Mat4::from_translation(Vec3::new(1000.0 + i as f32, 0.0, 0.0)),
            Sprite::default(),
        );
    }
    renderer.limit_memory(4 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    stores.scene.set(1 << 17, far, &gray, 2);

    for i in 0..MOST {
        let data = RenderData {
            canvas: &huge_canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        assert!(
            !rendered(&mut renderer, data),
            "unfit fallback frame {i} should skip"
        );
    }
    for code in [gg_gpu::codes::GPU_OUT_OF_MEMORY, codes::RENDERER_FAILED] {
        let data = RenderData {
            canvas: &huge_canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        let error = renderer.render(data).expect_err(code.as_str());
        assert_eq!(error.code(), code, "{error:#}");
    }
    shut_down(renderer);
}
