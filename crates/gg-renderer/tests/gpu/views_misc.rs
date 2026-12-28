//! GPU tests for views, depth, LODs, models, skinning, particles, picks, scaled views, and pipelines.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::PI;
use std::f32::consts::SQRT_2;
use std::fs;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_gpu::harness;
use gg_renderer::{
    AlphaMode, AmbientOcclusion, Antialiasing, AutoExposure, Births, Blend, Bursts, Circle,
    Clearcoat, DrawCounts, Draws, EguiFrame, Emission, EmitterShape, Fog, Grid, GridLines, Line,
    Lod, Lods, Material, MeshDraw, Mipmaps, ModelMesh, ModelVertex, MotionBlur, Outline, Panel,
    Particles, PixelPick, Pixels, Projection, Reflections, RenderData, RenderLight,
    RenderLightKind, Renderer, Sampled, Sampler, Settings, Shaders, SkinVertex, SkyImage, Sprite,
    Texture, ViewCallback, ViewMode, Viewpoint, Viewport, Wrap, codes,
};

use crate::support::*;

/// The `meshes` scene and a band of a texel a pixel, in a view resized each frame.
///
/// The view is whole, then shut (only the clear color), then sizes where only one side changes at
/// a time. The 160 by 160 frame is the reference, and the same size again must match it. Pixels
/// that differ:
///
/// - the image left its first size: 15,217;
/// - the aspect ratio from the whole image: 8,917;
/// - the view at the image's corner: 22,662; past its place: 38,400;
/// - the image remade a frame late, or only for a new width: 8,523;
/// - shown a pixel off: the band's 3,200.
///
/// The fourth frame remakes the image the third may still use. Validation sees the image destroyed
/// only once the GPU is done.
pub(crate) fn views_match_their_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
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
    let flat = flat_shader(&mut stores.shaders);
    let colored = (stores.shaders)
        .add::<[f32; 7], ()>("vertex color", &shader("vertex_color.slang"), Blend::Opaque)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let corner = |[x, y, z]: [f32; 3], [r, g, b, a]: [f32; 4]| [x, y, z, r, g, b, a];
    let vertices = [
        corner([0.0, 0.5, 0.0], [1.0, 0.0, 0.0, 1.0]),
        corner([0.5, -0.5, 0.0], [0.0, 1.0, 0.0, 1.0]),
        corner([-0.5, -0.5, 0.0], [0.0, 0.0, 1.0, 1.0]),
    ];
    let triangle = (stores.meshes)
        .add("triangle", &vertices, &[0, 1, 2])
        .expect("a mesh");
    // Shifted a texel any way, each shows another color.
    let tile = [
        [255, 255, 255, 255],
        [255, 0, 0, 255],
        [0, 0, 255, 255],
        [0, 0, 0, 255],
    ];
    let tile = (stores.textures)
        .add("tile", [2, 2], tile.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let blue = Vec4::new(0.2, 0.3, 0.8, 1.0);
    draws.push(square, flat, transform(2.5, 30.0, [0.5, 0.5]), blue);
    let orange = Vec4::new(0.9, 0.4, 0.1, 1.0);
    draws.push(square, flat, transform(0.8, 0.0, [3.2, 1.8]), orange);
    draws.push(triangle, colored, transform(2.0, 0.0, [1.0, 0.5]), ());
    // Along the last view's bottom, a texel a pixel, centers on centers.
    let band = Sprite {
        texture: Some(tile),
        rect: [Vec2::ZERO, Vec2::new(80.0, 10.0)],
        sampler: Sampler::NearestRepeat,
        ..Sprite::default()
    };
    let along = Mat4::from_translation(Vec3::new(1.0, -1.25, 0.0))
        * Mat4::from_scale(Vec3::new(4.0, 0.5, 1.0));
    draws.push_sprite(along, band);

    let view = |origin, size| Viewport { origin, size };
    let views = [
        view([0, 0], [WIDTH, HEIGHT]),
        view([100, 20], [0, 160]),
        view([40, 10], [160, 180]),
        view([100, 20], [160, 160]),
        view([100, 20], [200, 140]),
        view([100, 20], [200, 160]),
        view([100, 20], [160, 160]),
        view([100, 20], [160, 160]),
        view([100, 20], [160, 160]),
    ];
    let read_back = |renderer: &mut Renderer| {
        (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back")
    };
    // Everything drawable first.
    settle(&mut renderer, &mut stores, views[0], viewpoint, &draws);
    let mut shown = None;
    for (frame, viewport) in views.into_iter().enumerate() {
        let data = stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        match frame {
            1 => {
                let pixels = read_back(&mut renderer);
                // `CLEAR`, encoded.
                let clear = [39, 48, 63, 255];
                for pixel in pixels.as_chunks::<4>().0 {
                    let close = pixel.iter().zip(clear).all(|(&a, b)| a.abs_diff(b) <= 1);
                    assert!(close, "a shut view left {pixel:?}, not the clear color");
                }
            }
            3 => {
                // The shut view's nothing, two frames later.
                assert_eq!(renderer.drawn(), DrawCounts::default());
                let pixels = read_back(&mut renderer);
                compare("views", WIDTH, HEIGHT, &pixels);
                shown = Some(pixels);
            }
            _ => {}
        }
    }
    // Two squares, a triangle and a sprite's quad.
    let drawn = DrawCounts {
        draws: 3,
        instances: 4,
        triangles: 7,
    };
    assert_eq!(renderer.drawn(), drawn);
    assert!(
        Some(read_back(&mut renderer)) == shown,
        "the view showed otherwise once it was 160 by 160 again and kept that size"
    );
    check(renderer, "views", WIDTH, HEIGHT);
}

/// Depth against its reference.
///
/// - Opaque squares cross, hide one drawn later, and stack in draw order at one z, like in 2D.
/// - An opaque square in front hides a sprite.
/// - Translucent sprites test depth without writing it.
///
/// The first frame's near square covers most of the view. Later frames clear their depth, so they
/// don't remember that square. Pixels that differ:
///
/// - if opaque squares don't write depth: 2,957;
/// - if sprites write it: 1,118;
/// - if sprites don't test it: 1,444.
pub(crate) fn depth_matches_its_reference() {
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
    let placed = |size: f32, turn: f32, at: [f32; 3]| {
        Mat4::from_scale_rotation_translation(
            Vec3::splat(size),
            Quat::from_rotation_y(math::to_radians(turn)),
            Vec3::from(at),
        )
    };
    let color = |r, g, b| Vec4::new(r, g, b, 1.0);
    let translucent = |color: [f32; 4]| Sprite {
        color: Vec4::from(color),
        ..Sprite::default()
    };
    let scene = |occluded: bool| {
        let mut draws = Draws::default();
        if occluded {
            let gray = color(0.5, 0.5, 0.5);
            draws.push(square, flat, placed(3.0, 0.0, [0.0, 0.0, 2.0]), gray);
        }
        let crossing = [(0.0, color(0.8, 0.1, 0.1)), (60.0, color(0.1, 0.7, 0.1))];
        for (turn, color) in crossing {
            draws.push(square, flat, placed(1.4, turn, [-1.8, 0.8, 0.0]), color);
        }
        let blue = color(0.1, 0.2, 0.8);
        draws.push(square, flat, placed(1.0, 0.0, [1.4, 0.9, 1.0]), blue);
        let yellow = color(0.8, 0.7, 0.1);
        draws.push(square, flat, placed(1.6, 0.0, [1.9, 0.6, -1.0]), yellow);
        let white = color(0.9, 0.9, 0.9);
        draws.push(square, flat, placed(0.8, 0.0, [-0.3, 1.6, 0.0]), white);
        let purple = color(0.4, 0.1, 0.6);
        draws.push(square, flat, placed(0.8, 0.0, [0.1, 1.4, 0.0]), purple);
        let magenta = color(0.8, 0.1, 0.6);
        draws.push(square, flat, placed(1.0, 0.0, [-1.5, -1.2, 0.3]), magenta);
        let behind = translucent([1.0, 1.0, 1.0, 0.6]);
        draws.push_sprite(placed(2.0, 0.0, [-1.95, -1.55, -0.8]), behind);
        let nearer = translucent([0.1, 0.9, 0.9, 0.5]);
        draws.push_sprite(placed(1.2, 0.0, [1.2, -1.1, 0.5]), nearer);
        let farther = translucent([0.9, 0.5, 0.1, 0.5]);
        draws.push_sprite(placed(1.4, 0.0, [1.6, -0.8, -0.5]), farther);
        draws
    };
    for frame in 0..3 {
        let draws = scene(frame == 0);
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &scene(false),
    );
    check(renderer, "depth", WIDTH, HEIGHT);
}

/// Ten instances of a square with two levels of detail, against their reference.
///
/// Level 0 is the square's two triangles. Level 1 is another triangle, the square's lower left
/// half, whose error spans a pixel 6.4 from the camera. Near instances show whole squares, and far
/// ones halves. Picks read each instance's ID back.
///
/// - Five opaque, near and far mixed: drawn by level, in two draws, not four.
/// - Five blended, drawn in order: four draws.
/// - Counted: 6 draws, 10 instances, 15 triangles. All at level 0 would make 20 triangles, and all
///   at level 1 would make 10, in 2 draws each.
pub(crate) fn levels_of_detail_match_their_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 100 / distance pixels a unit.
    let viewpoint = Viewpoint {
        projection: Projection::Perspective {
            fov: FRAC_PI_2,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = |stores: &mut Stores, name, blend| {
        (stores.shaders)
            .add::<[f32; 3], Vec4>(name, &shader("flat_color.slang"), blend)
            .expect("a shader")
    };
    let opaque = flat(&mut stores, "flat color", Blend::Opaque);
    let blended = flat(&mut stores, "flat color blended", Blend::Alpha);
    let corners = [
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
    ];
    // Level 1's half is neither of level 0's, so a wrong start shows.
    let indices = [0, 1, 2, 2, 3, 0, 3, 0, 1];
    let lods = Lods {
        levels: vec![
            Lod {
                start: 0,
                count: 6,
                error: 0.0,
            },
            Lod {
                start: 6,
                count: 3,
                error: 0.05,
            },
        ],
        center: Vec3::ZERO,
        radius: SQRT_2,
    };
    let square = (stores.meshes)
        .add_lods("square", &corners, &indices, lods)
        .expect("a mesh");
    // Center in pixels, distance, color, level. Level 1's error spans 0.05 * 100 / (distance -
    // 1.41) pixels: 1.6 at 4.5, 0.66 at 9.
    let blue = Vec4::new(0.1, 0.2, 0.8, 1.0);
    let orange = Vec4::new(0.9, 0.4, 0.1, 1.0);
    let green = Vec4::new(0.1, 0.7, 0.2, 1.0);
    let yellow = Vec4::new(0.8, 0.7, 0.1, 1.0);
    let violet = Vec4::new(0.6, 0.2, 0.9, 1.0);
    let see_through = |color: Vec4| Vec4::new(color.x, color.y, color.z, 0.6);
    let top = [
        ([30.0, 55.0], 4.5, orange, 0),
        ([95.0, 55.0], 9.0, green, 1),
        ([160.0, 55.0], 4.0, blue, 0),
        ([225.0, 55.0], 12.0, yellow, 1),
        ([290.0, 55.0], 10.0, violet, 1),
    ];
    let bottom = [
        ([30.0, 150.0], 9.0, see_through(violet), 1),
        ([95.0, 150.0], 4.5, see_through(orange), 0),
        ([160.0, 150.0], 4.0, see_through(green), 0),
        ([225.0, 150.0], 12.0, see_through(blue), 1),
        ([290.0, 150.0], 5.0, see_through(yellow), 0),
    ];
    let rows = [(opaque, top), (blended, bottom)];
    let instances = (rows.into_iter()).flat_map(|(shader, row)| row.map(|row| (shader, row)));
    let mut draws = Draws::default();
    let mut picks = Vec::new();
    // ID; pixels inside and outside level 1's triangle, 3 or more off level 0's diagonal at 12;
    // color; level.
    let mut shows = Vec::new();
    for (id, (shader, ([x, y], depth, color, level))) in (1..).zip(instances) {
        let at = Vec3::new(
            (x - 160.0) * depth / 100.0,
            (100.0 - y) * depth / 100.0,
            -depth,
        );
        let draw = MeshDraw::new(square, shader, color);
        draws.push_draw(Mat4::from_translation(at), &draw, id);
        let pixels = |[mesh_x, mesh_y]: [f32; 2]| {
            let at = [x + mesh_x * 100.0 / depth, y - mesh_y * 100.0 / depth];
            at.map(|side| side as u32)
        };
        let (inside, outside) = (pixels([-0.7, -0.2]), pixels([0.2, 0.7]));
        picks.push(PixelPick {
            tag: id,
            pixel: inside,
        });
        shows.push((id, inside, outside, color, level));
    }
    // Everything drawable first; then three frames, more than the first's picks need.
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let drew = DrawCounts {
        draws: 6,
        instances: 10,
        triangles: 15,
    };
    for frame in 0..3 {
        let asked: &[PixelPick] = if frame == 0 { &picks } else { &[] };
        let data = RenderData {
            picks: asked,
            ..stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    assert_eq!(
        renderer.drawn(),
        drew,
        "the first frame's, as the third began"
    );
    let found: Vec<(u64, u64)> = shows.iter().map(|&(id, ..)| (id, id)).collect();
    assert_eq!(renderer.picked(), found, "each pick found its instance");

    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    let pixel = |[x, y]: [u32; 2]| {
        let at = ((y * WIDTH + x) * 4) as usize;
        <[u8; 3]>::try_from(&frame[at..at + 3]).expect("a pixel")
    };
    let clear = pixel([2, 2]);
    for (id, inside, outside, color, level) in shows {
        // Blended over the clear color in linear space.
        let over = |channel: usize| color[channel] * color.w + CLEAR[channel] * (1.0 - color.w);
        let expected = [0, 1, 2].map(over).map(encoded);
        let shown = pixel(inside);
        let close = (shown.iter().zip(expected)).all(|(&got, want)| got.abs_diff(want) <= 3);
        assert!(close, "instance {id} shows {shown:?}, not {expected:?}");
        let other = pixel(outside);
        match level {
            0 => assert_eq!(other, shown, "instance {id}'s other half"),
            _ => assert_eq!(other, clear, "instance {id}'s other half"),
        }
    }
    compare("levels", WIDTH, HEIGHT, &frame);
}

/// Models with materials against their reference.
///
/// - Squares wound like glTF's fronts: facing the camera, turned away, mirrored (so clockwise),
///   both, and double-sided. Each is culled or drawn as its facing and sides say.
/// - A masked square, mirrored, drawn after the mirrored ones on another pipeline that keeps their
///   faces.
/// - A blended square over an opaque one.
/// - Corner colors multiplied by the material's.
///
/// Each run of one mesh and shader drawing the same faces is one draw.
pub(crate) fn models_match_their_reference() {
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
    // Like `model_square`, with `colors` counterclockwise from its bottom left.
    let mut square = |name, colors: [Vec4; 4]| {
        let corner = |[x, y]: [f32; 2], uv: [f32; 2], color| ModelVertex {
            position: Vec3::new(x, y, 0.0),
            uv: Vec2::from(uv),
            color,
            normal: Vec3::Z,
            tangent: Vec4::X,
        };
        let corners = [
            corner([-0.5, -0.5], [0.0, 1.0], colors[0]),
            corner([0.5, -0.5], [1.0, 1.0], colors[1]),
            corner([0.5, 0.5], [1.0, 0.0], colors[2]),
            corner([-0.5, 0.5], [0.0, 0.0], colors[3]),
        ];
        add_model(&mut stores.meshes, name, &corners, &[0, 1, 2, 2, 3, 0])
    };
    let plain = square("square", [Vec4::ONE; 4]);
    let (red_corner, green_corner) = (Vec4::new(1.0, 0.0, 0.0, 1.0), Vec4::new(0.0, 1.0, 0.0, 1.0));
    let blue_corner = Vec4::new(0.0, 0.0, 1.0, 1.0);
    let corners = [red_corner, green_corner, blue_corner, Vec4::ONE];
    let colored = square("colored square", corners);
    // The left column at least half opaque, the right less.
    let cutout = [
        [255, 64, 64, 255],
        [64, 255, 64, 40],
        [64, 64, 255, 200],
        [255, 255, 64, 100],
    ];
    let cutout = (stores.textures)
        .add("cutout", [2, 2], cutout.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let material = |color: [f32; 4], alpha, double_sided| Material {
        base_color: Vec4::from(color),
        alpha,
        double_sided,
        ..Material::default()
    };
    let placed = |[x, y, z]: [f32; 3], turned: bool, mirrored: bool| {
        let turn = if turned { PI } else { 0.0 };
        let scale = Vec3::new(if mirrored { -0.9 } else { 0.9 }, 0.9, 0.9);
        Mat4::from_translation(Vec3::new(x, y, z))
            * Mat4::from_scale(scale)
            * Mat4::from_rotation_y(turn)
    };
    let opaque = |color, double_sided| material(color, AlphaMode::Opaque, double_sided);
    let red = opaque([0.8, 0.1, 0.1, 1.0], false);
    let green = opaque([0.1, 0.7, 0.1, 1.0], false);
    let blue = opaque([0.1, 0.2, 0.8, 1.0], false);
    let yellow = opaque([0.8, 0.7, 0.1, 1.0], false);
    let white = opaque([0.9, 0.9, 0.9, 1.0], true);
    let cyan = opaque([0.1, 0.7, 0.8, 1.0], false);
    let masked = Material {
        base_color_texture: Sampled {
            texture: cutout,
            nearest: true,
            wrap: Wrap::Clamp,
        },
        ..material([1.0; 4], AlphaMode::Mask { cutoff: 0.5 }, false)
    };
    let blended = material([0.9, 0.1, 0.8, 0.5], AlphaMode::Blend, false);
    let tinted = opaque([1.0, 0.5, 1.0, 1.0], false);
    let (materials, shaders) = (&mut stores.materials, &mut stores.shaders);
    let mut draw = |mesh, material: &Material| {
        let material = materials.add(material);
        MeshDraw::with_material(mesh, material, materials, shaders)
    };
    let scene = [
        (draw(plain, &red), placed([-2.0, 0.9, 0.0], false, false)),
        (draw(plain, &green), placed([-1.0, 0.9, 0.0], true, false)),
        (draw(plain, &blue), placed([0.0, 0.9, 0.0], false, true)),
        (draw(plain, &yellow), placed([1.0, 0.9, 0.0], true, true)),
        (draw(plain, &masked), placed([-1.6, -0.9, 0.0], false, true)),
        (draw(plain, &white), placed([2.0, 0.9, 0.0], true, false)),
        (draw(plain, &cyan), placed([0.0, -0.9, -0.2], false, false)),
        (
            draw(plain, &blended),
            placed([0.3, -0.7, 0.2], false, false),
        ),
        (
            draw(colored, &tinted),
            placed([1.6, -0.9, 0.0], false, false),
        ),
    ];
    let mut draws = Draws::default();
    for (draw, transform) in &scene {
        draws.push_draw(*transform, draw, 0);
    }
    for _ in 0..2 {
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
    // The two turned away single-sided squares, cut into meshlets, are culled by their cones.
    let turned_away = if CUT_MESHLETS.load(Ordering::Relaxed) {
        4
    } else {
        0
    };
    let drawn = DrawCounts {
        draws: 6,
        instances: 9,
        triangles: 18 - turned_away,
    };
    let viewport = filling([WIDTH, HEIGHT]);
    // Counted past the frame they became drawable in, because that frame drew meshlets by their
    // indices.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let drew = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    assert_eq!(drew, drawn);
    check(renderer, "models", WIDTH, HEIGHT);
}

/// Tinted plates of white materials over a white floor, against their reference.
///
/// The scene holds some plates, and the others are pushed. A light points down 2 for each 1 along
/// +X, so it shadows the plates a unit along +X.
///
/// - At X -2, opaque: untinted, red and green.
/// - At X 1: masked blue; masked at a quarter alpha, below its cutoff, so neither it nor its shadow
///   shows; and blended yellow at half alpha.
pub(crate) fn tinted_models_match_their_reference() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let materials = [
        white,
        Material {
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            ..white
        },
        Material {
            alpha: AlphaMode::Blend,
            ..white
        },
    ];
    let [opaque, masked, blended] = materials.map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let tint = |draw: &MeshDraw, [r, g, b, a]: [f32; 4]| {
        draw.tinted(Vec4::new(r, g, b, a), &stores.shaders)
    };
    let plate = |x: f32, z: f32| facing_up(1.0, Vec3::new(x, 2.0, z));
    let held = [
        (opaque, plate(-2.0, -2.5)),
        (tint(&opaque, [1.0, 0.2, 0.2, 1.0]), plate(-2.0, 0.0)),
        (tint(&masked, [1.0, 1.0, 1.0, 0.25]), plate(1.0, 0.0)),
    ];
    let pushed = [
        (opaque, facing_up(20.0, Vec3::ZERO)),
        (tint(&opaque, [0.2, 1.0, 0.2, 1.0]), plate(-2.0, 2.5)),
        (tint(&masked, [0.2, 0.2, 1.0, 1.0]), plate(1.0, -2.5)),
        (tint(&blended, [1.0, 1.0, 0.2, 0.5]), plate(1.0, 2.5)),
    ];
    let mut draws = Draws::default();
    draws.draw_scene();
    for (slot, (draw, at)) in (0..).zip(held) {
        stores.scene.set(slot, at, &draw, u64::from(slot) + 1);
    }
    for (draw, at) in pushed {
        draws.push_draw(at, &draw, 0);
    }
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = frame_pixels(&mut renderer);
    // The pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| {
        let pixel = [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32];
        pixel_at(&frame, SIZE, pixel)
    };
    let (plain, red, green) = (at(-2.0, -2.5), at(-2.0, 0.0), at(-2.0, 2.5));
    assert!(plain[0] > 100 && plain[0] == plain[1], "untinted {plain:?}");
    assert!(red[0] > 100 && red[1] < red[0] / 2, "red {red:?}");
    assert!(green[1] > 100 && green[0] < green[1] / 2, "green {green:?}");
    let blue = at(1.0, -2.5);
    assert!(blue[2] > 100 && blue[0] < blue[2] / 2, "blue {blue:?}");
    // The faded masked plate shows the floor unshadowed, like the floor farther along +X.
    let floor = at(3.0, 0.0);
    assert!(close(at(1.0, 0.0), floor), "the faded plate");
    assert!(close(at(2.0, 0.0), floor), "the faded plate's shadow");
    check(renderer, "tinted_models", SIZE, SIZE);
}

/// Unlit white squares, tinted or not, show their tints when drawn and when traced.
///
/// The squares are held by the scene or pushed, under no light or sky. A masked square tinted below
/// its cutoff shows what's behind it. Through ray queries, they are traced only on a GPU with them.
pub(crate) fn path_traced_tints_show_as_the_rasters() {
    const SIZE: u32 = 64;
    let tracing = tracing_renderer(SIZE, SIZE);
    let traces = tracing.is_some();
    let mut renderer = tracing.unwrap_or_else(|| renderer(SIZE, SIZE));
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let unlit = Material {
        unlit: true,
        ..Material::default()
    };
    let materials = [
        unlit,
        Material {
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            ..unlit
        },
    ];
    let [opaque, masked] = materials.map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let tints = [
        Vec4::new(0.5, 0.25, 1.0, 1.0),
        Vec4::new(1.0, 1.0, 1.0, 0.25),
        Vec4::new(0.25, 1.0, 0.5, 1.0),
        Vec4::new(0.5, 0.5, 0.25, 1.0),
    ];
    let tinted = |draw: &MeshDraw, tint| draw.tinted(tint, &stores.shaders);
    // 16 pixels a unit: the scene's at Z -1, the pushed at Z 1, X -1, 0 and 1 in turn.
    let up = |x: f32, z: f32| facing_up(1.0, Vec3::new(x, 0.0, z));
    let held = [
        (opaque, up(-1.0, -1.0)),
        (tinted(&opaque, tints[0]), up(0.0, -1.0)),
        (tinted(&masked, tints[1]), up(1.0, -1.0)),
    ];
    let pushed = [
        (tinted(&opaque, tints[2]), up(-1.0, 1.0)),
        (tinted(&masked, tints[3]), up(0.0, 1.0)),
    ];
    let mut draws = Draws::default();
    draws.draw_scene();
    for (slot, (draw, at)) in (0..).zip(held) {
        stores.scene.set(slot, at, &draw, u64::from(slot) + 1);
    }
    for (draw, at) in pushed {
        draws.push_draw(at, &draw, 0);
    }
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frames = vec![(frame_pixels(&mut renderer), "raster")];
    if traces {
        let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 4);
        frames.push((traced, "traced"));
    }
    let centers = [[16, 16], [32, 16], [48, 16], [16, 48], [32, 48], [48, 48]];
    for (frame, what) in &frames {
        let [plain, a, faded, b, c, empty] =
            centers.map(|center| linear_mean(frame, SIZE, center, 4));
        let expected = [
            (plain, Vec3::ONE),
            (a, tints[0].truncate()),
            (b, tints[2].truncate()),
            (c, tints[3].truncate()),
            (faded, empty),
        ];
        for (i, (shown, expected)) in expected.into_iter().enumerate() {
            assert!(
                (shown - expected).abs().max_element() < 0.02,
                "{what}: square {i} shows {shown}, not {expected}"
            );
        }
    }
    shut_down(renderer);
}

/// Black squares with an emissive show it, added to their materials' emission, when drawn and
/// when traced.
///
/// The squares are held by the scene or pushed. A sun shines up at their backs, and there's no sky,
/// so only emission shows: with no light at all, surfaces show their base colors. Two emissives on
/// one draw add. A blended square shows its emissive too; the path tracer traces only
/// opaque and masked draws. Through ray queries, they are traced only on a GPU with them.
pub(crate) fn emissive_draws_add_to_their_emission_when_drawn_and_traced() {
    const SIZE: u32 = 64;
    let tracing = tracing_renderer(SIZE, SIZE);
    let traces = tracing.is_some();
    let mut renderer = tracing.unwrap_or_else(|| renderer(SIZE, SIZE));
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let glowing = Material {
        emissive: Vec3::new(0.25, 0.0, 0.0),
        ..black
    };
    let blended = Material {
        alpha: AlphaMode::Blend,
        ..black
    };
    let [black, glowing, blended] = [black, glowing, blended].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let emissives = [
        Vec3::new(0.5, 0.25, 0.75),
        Vec3::new(0.0, 0.5, 0.25),
        Vec3::new(0.25, 0.25, 0.0),
        Vec3::new(0.75, 0.0, 0.5),
    ];
    let emitting = |draw: &MeshDraw, emissive| draw.emitting(emissive, &stores.shaders);
    // 16 pixels a unit: the scene's at Z -1, the pushed at Z 1, X -1, 0 and 1 in turn.
    let up = |x: f32, z: f32| facing_up(1.0, Vec3::new(x, 0.0, z));
    let held = [
        (black, up(-1.0, -1.0)),
        (emitting(&black, emissives[0]), up(0.0, -1.0)),
        (emitting(&glowing, emissives[1]), up(1.0, -1.0)),
    ];
    let twice = emitting(&emitting(&black, emissives[2]), emissives[2]);
    let pushed = [
        (twice, up(-1.0, 1.0)),
        (emitting(&blended, emissives[3]), up(0.0, 1.0)),
    ];
    let mut draws = Draws::default();
    draws.draw_scene();
    for (slot, (draw, at)) in (0..).zip(held) {
        stores.scene.set(slot, at, &draw, u64::from(slot) + 1);
    }
    for (draw, at) in pushed {
        draws.push_draw(at, &draw, 0);
    }
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::Y, None)];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frames = vec![(frame_pixels(&mut renderer), "raster")];
    if traces {
        let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 4);
        frames.push((traced, "traced"));
    }
    let centers = [[16, 16], [32, 16], [48, 16], [16, 48], [32, 48]];
    for (frame, what) in &frames {
        let [plain, a, b, c, d] = centers.map(|center| linear_mean(frame, SIZE, center, 4));
        let mut expected = vec![
            (plain, Vec3::ZERO),
            (a, emissives[0]),
            (b, emissives[1] + Vec3::new(0.25, 0.0, 0.0)),
            (c, emissives[2] * 2.0),
        ];
        if *what == "raster" {
            expected.push((d, emissives[3]));
        }
        for (i, (shown, expected)) in expected.into_iter().enumerate() {
            assert!(
                (shown - expected).abs().max_element() < 0.02,
                "{what}: square {i} shows {shown}, not {expected}"
            );
        }
    }
    shut_down(renderer);
}

/// A skinned strip of two joints, at its foot and middle, against its reference, opaque and blending.
///
/// Copies of the strip show its top turned, slid, and, given no skin this frame, straight up as
/// bound. Each copy is its own mesh, posed apart, like each skinned model's instance is.
pub(crate) fn skinned_meshes_move_with_their_joints() {
    for alpha in [AlphaMode::Opaque, AlphaMode::Blend] {
        skinned_strips_match_their_reference(alpha);
    }
}

fn skinned_strips_match_their_reference(alpha: AlphaMode) {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 0.1,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    // Joint 0 moves the lowest two rows, each joint moves the middle one by half, and joint 1 moves
    // the rest.
    let rows = [-1.0, -0.5, 0.0, 0.5, 1.0];
    let mut vertices = Vec::new();
    let mut skin = Vec::new();
    for (row, y) in rows.into_iter().enumerate() {
        let weights = match row {
            0 | 1 => [1.0, 0.0, 0.0, 0.0],
            2 => [0.5, 0.5, 0.0, 0.0],
            _ => [0.0, 1.0, 0.0, 0.0],
        };
        for x in [-0.25, 0.25] {
            vertices.push(ModelVertex {
                position: Vec3::new(x, y, 0.0),
                uv: Vec2::ZERO,
                color: Vec4::ONE,
                normal: Vec3::Z,
                tangent: Vec4::X,
            });
            skin.push(SkinVertex::new([0, 1, 0, 0], weights));
        }
    }
    let indices: Vec<u32> = (0..4)
        .flat_map(|row| {
            let at = 2 * row;
            [at, at + 1, at + 3, at + 3, at + 2, at]
        })
        .collect();
    let reach = [Vec3::new(-1.5, -1.5, -0.5), Vec3::new(1.5, 1.5, 0.5)];
    let strip = ModelMesh::pack_skinned("strip", &vertices, indices, Vec::new(), skin, reach)
        .expect("a mesh");
    let copies = ["bent strip", "slid strip", "straight strip"]
        .map(|name| stores.meshes.add_model(name, &strip).expect("a mesh"));
    let material = Material {
        base_color: Vec4::new(0.9, 0.5, 0.1, 1.0),
        unlit: true,
        double_sided: true,
        alpha,
        ..Material::default()
    };
    let material = stores.materials.add(&material);
    let (materials, shaders) = (&mut stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    for (copy, x) in copies.into_iter().zip([-1.6, 0.0, 1.6]) {
        let draw = MeshDraw::with_material(copy, material, materials, shaders);
        draws.push_draw(Mat4::from_translation(Vec3::new(x, 0.0, 0.0)), &draw, 0);
    }
    // About the strip's middle, where joint 1 was bound.
    let bent = Mat4::from_rotation_z(PI / 4.0);
    let slid = Mat4::from_translation(Vec3::new(0.5, 0.0, 0.0));
    draws.skin(copies[0], [Mat4::IDENTITY, bent]);
    draws.skin(copies[1], [Mat4::IDENTITY, slid]);
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    render_without_ui(
        &mut renderer,
        stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws),
    );
    check(renderer, "skinned", WIDTH, HEIGHT);
}

/// A stationary skinned mesh writes per-vertex limb motion from its previous frame's pose.
///
/// - Frame 1 (no previous pose): zero limb motion blur.
/// - Frame 2 (joint 1 translates while instance transform stays identity): strong motion blur on
///   the moving upper limb's edges, zero blur on the stationary foot, and zero smear across the
///   limb's interior seam under TAA.
/// - Frame 3 (joint holds still at the new pose): zero limb motion blur.
/// - Frame 4 (`cut = true` with joint moving): zero limb motion blur.
pub(crate) fn skinned_limbs_write_per_vertex_motion() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 128;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // Orthographic at 32 pixels per world unit (x in [-4, 4], y in [-2, 2]).
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 0.1,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    // Joint 0 holds the lowest two rows still; joint 1 translates the upper two rows along +X.
    let rows = [-1.0, -0.5, 0.0, 0.5, 1.0];
    let mut vertices = Vec::new();
    let mut skin = Vec::new();
    for (row, y) in rows.into_iter().enumerate() {
        let weights = match row {
            0 | 1 => [1.0, 0.0, 0.0, 0.0],
            2 => [0.5, 0.5, 0.0, 0.0],
            _ => [0.0, 1.0, 0.0, 0.0],
        };
        for (x, u) in [(-0.25, 0.0), (0.25, 1.0)] {
            vertices.push(ModelVertex {
                position: Vec3::new(x, y, 0.0),
                uv: Vec2::new(u, 0.5),
                color: Vec4::ONE,
                normal: Vec3::Z,
                tangent: Vec4::X,
            });
            skin.push(SkinVertex::new([0, 1, 0, 0], weights));
        }
    }
    let indices: Vec<u32> = (0..4)
        .flat_map(|row| {
            let at = 2 * row;
            [at, at + 1, at + 3, at + 3, at + 2, at]
        })
        .collect();
    let reach = [Vec3::new(-1.5, -1.5, -0.5), Vec3::new(1.5, 1.5, 0.5)];
    let strip = ModelMesh::pack_skinned("limb", &vertices, indices, Vec::new(), skin, reach)
        .expect("a mesh");
    let mesh = stores.meshes.add_model("limb", &strip).expect("a mesh");
    // Two crisp vertical halves (orange left, cyan right) so TAA smear across the seam shows.
    let halves = [[255u8, 180, 60, 255], [60, 220, 255, 255]];
    let texture = (stores.textures)
        .add("limb halves", [2, 1], halves.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let material = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        base_color_texture: Sampled {
            texture,
            nearest: true,
            wrap: Wrap::Clamp,
        },
        unlit: true,
        double_sided: true,
        ..Material::default()
    });
    let draw = MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders);
    let viewport = filling(size);
    // Stream mesh and texture without running skinning, so Frame 1 truly has no previous pose.
    let empty = Draws::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &empty);

    let draws_at = |shift_x: f32| {
        let mut draws = Draws::default();
        draws.push_draw(Mat4::IDENTITY, &draw, 0);
        let moved = Mat4::from_translation(Vec3::new(shift_x, 0.0, 0.0));
        draws.skin(mesh, [Mat4::IDENTITY, moved]);
        draws
    };
    let pose_05 = draws_at(0.5);
    let pose_075 = draws_at(0.75);
    let pose_10 = draws_at(1.0);
    let blur = Some(MotionBlur { shutter: 0.5 });

    let mut render =
        |draws: &Draws, motion_blur: Option<MotionBlur>, antialiasing: Antialiasing, cut: bool| {
            let data = RenderData {
                motion_blur,
                antialiasing,
                cut,
                ..stores.data(viewport, viewpoint, draws)
            };
            render_without_ui(&mut renderer, data);
            frame_pixels(&mut renderer)
        };

    // Frame 1: first skinned frame (no previous pose), already off bind pose -> zero blur.
    let first_frame = render(&pose_05, blur, Antialiasing::None, false);
    // Frame 2: joint 1 translates +0.5 world (+16 px) while instance stays identity -> blurs.
    let moving_frame = render(&pose_10, blur, Antialiasing::None, false);
    // Frame 3: joint 1 holds still at 1.0 -> zero blur.
    let still_frame = render(&pose_10, blur, Antialiasing::None, false);
    // Frame 4: cut frame while joint 1 moves back to 0.5 -> cut resets skinning history.
    let cut_frame = render(&pose_05, blur, Antialiasing::None, true);

    // Unblurred references for both poses.
    let sharp_05 = render(&pose_05, None, Antialiasing::None, false);
    let sharp_10 = render(&pose_10, None, Antialiasing::None, false);

    // Sanity check: upper limb at shift_x = 1.0 spans x in [152, 168), y in [32, 48).
    assert!(
        pixel_at(&sharp_10, WIDTH, [153, 40])[0] > 230
            && pixel_at(&sharp_10, WIDTH, [166, 40])[2] > 230,
        "skinned upper limb did not render at its expected pose"
    );

    assert!(
        first_frame == sharp_05,
        "first skinned frame blurs without a previous pose"
    );
    assert!(
        still_frame == sharp_10,
        "holding a skinned pose still blurs"
    );
    assert!(
        cut_frame == sharp_05,
        "cut frame blurs a skinned limb across the cut"
    );

    // Upper limb's outer side edges (x = 151 and x = 168, rows 34..46) blur strongly in Frame 2.
    let edge_blur = |x: u32| {
        let rows = 34..46;
        let sum: f32 = (rows.clone())
            .map(|y| {
                let a = pixel_at(&moving_frame, WIDTH, [x, y]);
                let b = pixel_at(&sharp_10, WIDTH, [x, y]);
                (0..3)
                    .map(|c| (decoded(a[c]) - decoded(b[c])).abs())
                    .sum::<f32>()
                    / 3.0
            })
            .sum();
        sum / rows.len() as f32
    };
    for x in [151, 168] {
        let blurs = edge_blur(x);
        assert!(
            blurs > 0.1,
            "moving skinned limb's edge blurs only {blurs} at x = {x}"
        );
    }

    // Stationary lower foot (rows 84..96, past the moving middle's 4-pixel tiles) stays sharp.
    assert!(
        region(&moving_frame, WIDTH, [0, 84], [WIDTH, 12])
            == region(&sharp_10, WIDTH, [0, 84], [WIDTH, 12]),
        "stationary foot of skinned mesh blurs while only upper limb moves"
    );

    // Under TAA, hopping joint 1 by +0.25 world (+8 exact pixels, from [136, 152) to [144, 160))
    // keeps the orange/cyan seam at x = 151|152 sharp with zero smear against a settled frame at
    // the same Halton jitter phase.
    for frame in 0..16 {
        render(&pose_05, None, Antialiasing::Taa, frame == 0);
    }
    let taa_hop = render(&pose_075, None, Antialiasing::Taa, false);
    let mut taa_settled = Vec::new();
    for _ in 0..16 {
        taa_settled = render(&pose_075, None, Antialiasing::Taa, false);
    }
    let hop_limb = region(&taa_hop, WIDTH, [145, 34], [14, 12]);
    let settled_limb = region(&taa_settled, WIDTH, [145, 34], [14, 12]);
    let smear = apart(&hop_limb, &settled_limb);
    assert!(
        smear <= 12,
        "moving skinned limb smears by {smear} levels under TAA across its interior seam"
    );

    shut_down(renderer);
}

/// Particles between squares against their reference.
///
/// - a fountain blended by alpha;
/// - a fire adding light past 1 against drag;
/// - a burst of spinning sparks of a texture's cells.
///
/// The second frame's births lie along the fountain's move. The first frame's births are carried on
/// only by their ages. A third frame at the same time without births, like a paused world's, draws
/// the same.
pub(crate) fn particles_match_their_reference() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 96;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let mut squares = Draws::default();
    let back =
        Mat4::from_translation(Vec3::new(0.0, 0.0, -1.0)) * Mat4::from_scale(Vec3::splat(8.0));
    squares.push(square, flat, back, Vec4::new(0.08, 0.08, 0.1, 1.0));
    let front = Mat4::from_translation(Vec3::new(0.0, -0.9, 0.5))
        * Mat4::from_scale(Vec3::new(0.6, 0.3, 1.0));
    squares.push(square, flat, front, Vec4::new(0.3, 0.3, 0.32, 1.0));
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &squares);
    let disc = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [1.0; 2],
        spin: [0.0; 2],
        acceleration: Vec3::ZERO,
        drag: 0.0,
        size: [0.1; 2],
        color: [Vec4::ONE; 2],
        texture: None,
        cells: [1, 1],
        additive: false,
        lit: false,
        stretch: 0.0,
        softness: 0.0,
    };
    let fountain = Emission {
        shape: EmitterShape::Cone {
            angle: 0.35,
            radius: 0.05,
        },
        speed: [2.6, 3.2],
        lifetime: [1.0, 1.2],
        acceleration: Vec3::new(0.0, -6.0, 0.0),
        drag: 0.2,
        size: [0.12, 0.06],
        color: [Vec4::new(0.4, 0.7, 1.0, 0.9), Vec4::new(0.2, 0.4, 1.0, 0.0)],
        ..disc
    };
    let fire = Emission {
        shape: EmitterShape::Sphere { radius: 0.15 },
        speed: [0.1, 0.4],
        lifetime: [0.5, 0.9],
        acceleration: Vec3::new(0.0, 3.0, 0.0),
        drag: 1.5,
        size: [0.35, 0.1],
        color: [
            Vec4::new(4.0, 1.6, 0.4, 0.8),
            Vec4::new(1.5, 0.2, 0.05, 0.0),
        ],
        additive: true,
        lit: false,
        ..disc
    };
    let sparks = Emission {
        speed: [1.5, 2.5],
        lifetime: [0.6, 1.0],
        spin: [-6.0, 6.0],
        acceleration: Vec3::new(0.0, -3.0, 0.0),
        color: [Vec4::new(3.0, 2.0, 0.6, 1.0), Vec4::new(2.0, 0.6, 0.1, 0.0)],
        texture: Some(Texture::WHITE),
        cells: [2, 1],
        additive: true,
        lit: false,
        ..disc
    };
    let drawn =
        |id: u64, now: f64, most: u32, births: Births, bursts: Bursts, emission| Particles {
            id,
            fresh: false,
            most,
            now,
            tick: 1.0 / 64.0,
            births,
            bursts,
            emission,
        };
    // Births every `every` ticks from `time`, placed between `from`, at `then`, and `to`, at `now`.
    let births = |first, count, (time, every), (from, to), (then, now): (f64, f64)| Births {
        first,
        count,
        time,
        every,
        from,
        to,
        along: ((time - then) / (now - then)) as f32,
        step: (every / (now - then)) as f32,
    };
    let (fountain_at, moved, fire_at, sparks_at) =
        (at(-1.6, -1.2), at(-1.3, -1.2), at(0.0, -1.0), at(1.6, 0.3));
    let burst = Bursts {
        first: 0,
        count: 1,
        size: 48,
        skip: 0,
        time: 40.0,
        at: sparks_at,
    };
    let frames = [
        (
            32.0,
            births(0, 129, (0.0, 0.25), (fountain_at, fountain_at), (0.0, 32.0)),
            births(0, 161, (0.0, 0.2), (fire_at, fire_at), (0.0, 32.0)),
            Bursts::none(sparks_at),
        ),
        (
            48.0,
            births(129, 64, (32.25, 0.25), (fountain_at, moved), (32.0, 48.0)),
            births(161, 80, (32.2, 0.2), (fire_at, fire_at), (32.0, 48.0)),
            burst,
        ),
        (
            48.0,
            Births::none(moved),
            Births::none(fire_at),
            Bursts::none(sparks_at),
        ),
    ];
    let frame = |(now, spray, flame, burst): (f64, Births, Births, Bursts)| {
        let mut draws = Draws::default();
        draws.push(square, flat, back, Vec4::new(0.08, 0.08, 0.1, 1.0));
        draws.push(square, flat, front, Vec4::new(0.3, 0.3, 0.32, 1.0));
        draws.push_particles(drawn(1, now, 308, spray, Bursts::none(moved), fountain));
        draws.push_particles(drawn(2, now, 288, flame, Bursts::none(fire_at), fire));
        draws.push_particles(drawn(3, now, 48, Births::none(sparks_at), burst, sparks));
        draws
    };
    for drawn in &frames[..2] {
        let draws = frame(*drawn);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let born = frame_pixels(&mut renderer);
    let draws = frame(frames[2]);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    assert!(
        frame_pixels(&mut renderer) == born,
        "a frame at the same time without births draws the same"
    );
    check(renderer, "particles", WIDTH, HEIGHT);
}

/// A stretched particle draws along its motion, as long as its size and its streak, behind where
/// it is. One without a stretch draws round.
///
/// Each speeds up along +X from rest, a unit a pixel. At 1 s it goes 16 units a second, 8 units on
/// from its birth. A stretch of 2 s streaks it 32 units behind, besides its size of 8.
pub(crate) fn particles_stretch_along_their_motion() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let round = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [10.0; 2],
        spin: [0.0; 2],
        acceleration: Vec3::new(16.0, 0.0, 0.0),
        drag: 0.0,
        size: [8.0; 2],
        color: [Vec4::ONE; 2],
        texture: None,
        cells: [1, 1],
        additive: false,
        lit: false,
        stretch: 0.0,
        softness: 0.0,
    };
    let stretched = Emission {
        stretch: 2.0,
        ..round
    };
    // One particle born at (20, y) at tick 0, drawn at tick 64.
    let one = |id: u64, y: f32, emission: Emission| {
        let at = Mat4::from_translation(Vec3::new(20.0, y, 0.0));
        let births = Births {
            first: 0,
            count: 1,
            time: 0.0,
            every: 1.0,
            from: at,
            to: at,
            along: 1.0,
            step: 0.0,
        };
        Particles {
            id,
            fresh: false,
            most: 1,
            now: 64.0,
            tick: 1.0 / 64.0,
            births,
            bursts: Bursts::none(at),
            emission,
        }
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &Draws::default(),
    );
    // The frame they're born in, then one at the same time without births, which reads them back
    // as the reference test does.
    for born in [true, false] {
        let mut draws = Draws::default();
        for (id, y, emission) in [(1, 16.0, round), (2, -16.0, stretched)] {
            let drawn = one(id, y, emission);
            let births = if born {
                drawn.births
            } else {
                Births::none(drawn.births.to)
            };
            draws.push_particles(Particles { births, ..drawn });
        }
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let pixels = frame_pixels(&mut renderer);
    // The least and most columns and rows, of `rows`, that differ from the clear color.
    let drawn = |rows: std::ops::Range<u32>| {
        let mut bounds = [u32::MAX, u32::MAX, 0, 0];
        for y in rows.clone() {
            for x in 0..WIDTH {
                if !close(pixel_at(&pixels, WIDTH, [x, y]), CLEARED) {
                    bounds = [
                        bounds[0].min(x),
                        bounds[1].min(y),
                        bounds[2].max(x),
                        bounds[3].max(y),
                    ];
                }
            }
        }
        assert!(bounds[0] <= bounds[2], "nothing drew in rows {rows:?}");
        [
            bounds[2] - bounds[0] + 1,
            bounds[3] - bounds[1] + 1,
            bounds[0],
            bounds[2],
        ]
    };
    let [wide, tall, _, front] = drawn(0..HEIGHT / 2);
    assert!(wide.abs_diff(tall) <= 1, "round: {wide} by {tall}");
    let [long, thick, back, ahead] = drawn(HEIGHT / 2..HEIGHT);
    assert!(
        thick.abs_diff(tall) <= 1,
        "as thick as round: {thick}, {tall}"
    );
    assert!(
        long.abs_diff(wide + 32) <= 2,
        "streaked 32 units: {long}, {wide}"
    );
    assert!(
        ahead.abs_diff(front) <= 1,
        "its front where it is: {ahead}, {front}"
    );
    assert!(back + 30 <= front, "streaked behind: {back} to {ahead}");
}

/// Soft particles fade out in front of what's opaque behind them, by smoothstep over their
/// softness, and nowhere else. Only a frame drawing soft particles makes the view's distances, and
/// they change no other draw.
///
/// Black walls fill the view's lower half: the left a quarter of the softness behind the particles'
/// plane, and the right twice it. Additive discs of size 24 and softness 8 sit over the walls'
/// seam and over nothing. Of the light a hard disc adds, a soft one adds smoothstep of 1/4 over the
/// near wall, 0.156, and all of it elsewhere. Alike under an orthographic and a perspective
/// projection, without and with fog.
pub(crate) fn particles_fade_where_they_meet_what_is_opaque() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 64;
    const SOFTNESS: f32 = 8.0;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewport = filling([WIDTH, HEIGHT]);
    // From 64 units ahead of the particles' plane, z = 0, a unit a pixel there in both projections.
    let looking = |projection| Viewpoint {
        position: DVec3::new(0.0, 0.0, 64.0),
        projection,
        ..Viewpoint::default()
    };
    let projections = [
        Projection::Orthographic {
            height: HEIGHT as f32,
            near: 1.0,
            far: 256.0,
        },
        Projection::Perspective {
            fov: 2.0 * math::libm::atanf(0.5),
            near: 1.0,
        },
    ];
    // The walls' tops are at y = 0, and they meet at x = 0: the view's middle row and column.
    let wall = |x: f32, z: f32| {
        Mat4::from_translation(Vec3::new(x, -128.0, z)) * Mat4::from_scale(Vec3::splat(256.0))
    };
    let walled = |particles: &[Particles]| {
        let mut draws = Draws::default();
        draws.push(square, flat, wall(-128.0, -SOFTNESS / 4.0), Vec4::W);
        draws.push(square, flat, wall(128.0, -2.0 * SOFTNESS), Vec4::W);
        for &drawn in particles {
            draws.push_particles(drawn);
        }
        draws
    };
    let disc = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [10.0; 2],
        spin: [0.0; 2],
        acceleration: Vec3::ZERO,
        drag: 0.0,
        size: [24.0; 2],
        // Half white, so neither the walls nor the clear color clips the light it adds.
        color: [Vec4::new(0.5, 0.5, 0.5, 1.0); 2],
        texture: None,
        cells: [1, 1],
        additive: true,
        lit: false,
        stretch: 0.0,
        softness: SOFTNESS,
    };
    // A particle of emitter `id` at (0, y), born at tick 0 if `born`, drawn at tick 64.
    let one = |id: u64, y: f32, softness: f32, born: bool| {
        let at = Mat4::from_translation(Vec3::new(0.0, y, 0.0));
        let births = Births {
            first: 0,
            count: u32::from(born),
            time: 0.0,
            every: 1.0,
            from: at,
            to: at,
            along: 1.0,
            step: 0.0,
        };
        Particles {
            id,
            fresh: false,
            most: 1,
            now: 64.0,
            tick: 1.0 / 64.0,
            births,
            bursts: Bursts::none(at),
            emission: Emission { softness, ..disc },
        }
    };
    let pair =
        |softness: f32, born: bool| [one(1, -16.0, softness, born), one(2, 16.0, softness, born)];
    // Over the near wall, the far wall and nothing: the lower disc's left and right halves, and the
    // upper disc, as left, top, right and bottom.
    let regions = [[52, 36, 64, 60], [64, 36, 76, 60], [52, 4, 76, 28]];
    let thin = Fog {
        density: 0.004,
        falloff: 0.0,
        luminance: 0.05,
        volume: 0.0,
        ..Fog::default()
    };
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        looking(projections[0]),
        &walled(&[]),
    );
    for (projection, fog) in projections
        .into_iter()
        .flat_map(|seen| [(seen, None), (seen, Some(thin))])
    {
        let case = format!("{projection:?}, fogged {}", fog.is_some());
        // The frame's pixels, and whether it made the view's distances.
        let mut render = |draws: &Draws| {
            let data = RenderData {
                fog,
                list_images: true,
                ..stores.data(viewport, looking(projection), draws)
            };
            render_without_ui(&mut renderer, data);
            let made = (renderer.images().iter()).any(|image| image.name == "view distances");
            (frame_pixels(&mut renderer), made)
        };
        let (bare, made) = render(&walled(&[]));
        assert!(!made, "{case}: walls alone make distances");
        render(&walled(&pair(SOFTNESS, true)));
        let (soft, made) = render(&walled(&pair(SOFTNESS, false)));
        assert!(made, "{case}: soft particles make no distances");
        let (hard, made) = render(&walled(&pair(0.0, false)));
        assert!(!made, "{case}: hard particles make distances");
        // The linear light `pixels` add to the walls' alone over `region`.
        let added = |pixels: &[u8], [left, top, right, bottom]: [u32; 4]| {
            let mut sum = 0.0;
            for y in top..bottom {
                for x in left..right {
                    let [shown, under] =
                        [pixels, &bare].map(|frame| pixel_at(frame, WIDTH, [x, y]));
                    sum += (0..3)
                        .map(|c| decoded(shown[c]) - decoded(under[c]))
                        .sum::<f32>();
                }
            }
            sum
        };
        let [near, far, nothing] =
            regions.map(|region| added(&soft, region) / added(&hard, region));
        assert!(
            (near - 0.156).abs() < 0.03,
            "{case}: over the near wall, {near} of the light"
        );
        assert!(
            (far - 1.0).abs() < 0.03 && (nothing - 1.0).abs() < 0.03,
            "{case}: over the far wall, {far} of the light, and over nothing, {nothing}"
        );
        // An emitter with no particles yet makes the distances and the pass of what blends.
        let unborn = Particles {
            fresh: true,
            ..one(3, 0.0, SOFTNESS, false)
        };
        let (empty, made) = render(&walled(&[unborn]));
        assert!(made, "{case}: an unborn soft emitter makes no distances");
        assert!(
            empty == bare,
            "{case}: drawing what blends apart changes the walls"
        );
    }
}

/// A run of sprites and a run of model squares, against their reference.
///
/// Each sprite and square is 4 pixels, and they alternate two textures and samplers. An instance is
/// half a subgroup of 32, so subgroups mix textures. Indexing without `NonUniformResourceIndex`
/// makes 3,844 pixels differ on AMD's driver.
pub(crate) fn mixed_textures_match_their_reference() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 64;
    const SIDE: u32 = 4;
    let mut renderer = renderer(WIDTH, HEIGHT);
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
    // sRGB; the checker blends under a linear filter.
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
    let sprites = [
        Sprite {
            texture: Some(quadrants),
            sampler: Sampler::NearestClamp,
            ..Sprite::default()
        },
        Sprite {
            texture: Some(checker),
            sampler: Sampler::LinearClamp,
            ..Sprite::default()
        },
    ];
    let square = model_square(&mut stores.meshes);
    let nearest = Material {
        base_color_texture: Sampled {
            texture: quadrants,
            nearest: true,
            wrap: Wrap::Clamp,
        },
        ..Material::default()
    };
    let linear = Material {
        base_color_texture: Sampled {
            wrap: Wrap::Clamp,
            ..Sampled::of(checker)
        },
        ..Material::default()
    };
    let squares = [nearest, linear].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let (columns, rows) = (WIDTH / SIDE, HEIGHT / 2 / SIDE);
    let place = |column: u32, row: u32, top: f32| {
        let side = SIDE as f32;
        let x = (column as f32 + 0.5) * side - WIDTH as f32 / 2.0;
        let y = top - (row as f32 + 0.5) * side;
        Mat4::from_translation(Vec3::new(x, y, 0.0)) * Mat4::from_scale(Vec3::new(side, side, 1.0))
    };
    let mut draws = Draws::default();
    for row in 0..rows {
        for column in 0..columns {
            let sprite = sprites[((column + row) % 2) as usize];
            draws.push_sprite(place(column, row, HEIGHT as f32 / 2.0), sprite);
        }
    }
    for row in 0..rows {
        for column in 0..columns {
            let square = &squares[((column + row) % 2) as usize];
            draws.push_draw(place(column, row, 0.0), square, 0);
        }
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let instances = (columns * rows) as usize;
    let drawn = DrawCounts {
        draws: 2,
        instances: 2 * instances,
        triangles: 4 * instances,
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let drew = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    assert_eq!(drew, drawn, "each run is one instanced draw");
    check(renderer, "mixed_textures", WIDTH, HEIGHT);
}

/// Picks answer, two frames on, what drew on top in their own frame.
///
/// IDs hold a kind and the frame, and two overlapping sprites swap each frame. Picks through
/// transparent texels, past a circle's edge, on a layer's sprite of no entity and on the clear
/// answer what's behind, or 0. Picks outside the view are answered 0 at once. Two frames after a
/// frame without picks, no picks are answered.
pub(crate) fn picks_answer_what_their_frame_drew() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    // IDs' high halves; `TOP`, the pair's later.
    const MESH: u64 = 1;
    const MODEL: u64 = 2;
    const FIRST: u64 = 3;
    const SECOND: u64 = 4;
    const HALVED: u64 = 5;
    const BLENDED: u64 = 6;
    const TOP: u64 = 7;
    const ODD: u64 = 8;
    const CIRCLE: u64 = 9;
    const LINE: u64 = 10;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A unit a pixel.
    let viewport = Viewport {
        origin: [16, 8],
        size: [64, 48],
    };
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 48.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // In view pixels from its top left.
    let over = |[x0, y0]: [f32; 2], [x1, y1]: [f32; 2]| {
        let center = Vec3::new((x0 + x1) / 2.0 - 32.0, 24.0 - (y0 + y1) / 2.0, 0.0);
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(x1 - x0, y1 - y0, 1.0))
    };
    let flat = flat_shader(&mut stores.shaders);
    let mesh = MeshDraw::new(
        square(&mut stores.meshes),
        flat,
        Vec4::new(0.2, 0.3, 0.8, 1.0),
    );
    let model_square = model_square(&mut stores.meshes);
    let material = stores.materials.add(&Material::default());
    let model = MeshDraw::with_material(
        model_square,
        material,
        &stores.materials,
        &mut stores.shaders,
    );
    // Opaque on the left, wholly transparent on the right.
    let half = [[200, 40, 40, 255], [0, 0, 0, 0]];
    let half = (stores.textures)
        .add("half", [2, 1], half.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let halved = Sprite {
        texture: Some(half),
        sampler: Sampler::NearestClamp,
        ..Sprite::default()
    };
    let tinted = |color: [f32; 4]| Sprite {
        color: Vec4::from(color),
        ..Sprite::default()
    };
    let id = |kind: u64, frame: u64| kind << 32 | frame;
    let scene = |frame: u64, shaders: &mut Shaders| {
        let mut draws = Draws::default();
        let circle = Circle {
            color: Vec4::new(0.8, 0.8, 0.2, 1.0),
            ..Circle::default()
        };
        let circle = (over([2.0, 28.0], [18.0, 44.0]), circle, id(CIRCLE, frame));
        draws.extend_circles(shaders, [circle].into_iter());
        let line = Line {
            from: Vec3::new(10.0, -6.0, 0.0),
            to: Vec3::new(30.0, -6.0, 0.0),
            color: Vec4::new(0.9, 0.3, 0.9, 1.0),
            width: 3.0,
        };
        draws.push_line(shaders, Mat4::IDENTITY, line, id(LINE, frame));
        draws.push_draw(over([20.0, 2.0], [40.0, 22.0]), &mesh, id(MESH, frame));
        draws.push_draw(over([44.0, 2.0], [56.0, 14.0]), &model, id(MODEL, frame));
        let first = (over([2.0, 2.0], [12.0, 12.0]), tinted([0.9, 0.4, 0.1, 1.0]));
        let second = (over([6.0, 6.0], [16.0, 16.0]), tinted([0.1, 0.8, 0.3, 1.0]));
        let pair = [(first, FIRST), (second, SECOND)];
        let pair = if frame.is_multiple_of(2) {
            [pair[1], pair[0]]
        } else {
            pair
        };
        let pair = pair.map(|((at, sprite), kind)| (at, sprite, id(kind, frame)));
        draws.extend_sprites(pair.into_iter());
        let halved = (over([24.0, 4.0], [32.0, 12.0]), halved, id(HALVED, frame));
        let blended = tinted([1.0, 1.0, 1.0, 0.5]);
        let blended = (
            over([34.0, 14.0], [38.0, 20.0]),
            blended,
            id(BLENDED, frame),
        );
        draws.extend_sprites([halved, blended].into_iter());
        // A layer's, of no entity.
        draws.push_sprite(over([22.0, 14.0], [28.0, 20.0]), tinted([1.0; 4]));
        if !frame.is_multiple_of(2) {
            let odd = tinted([0.6, 0.6, 0.2, 1.0]);
            let odd = (over([56.0, 36.0], [64.0, 44.0]), odd, id(ODD, frame));
            draws.extend_sprites([odd].into_iter());
        }
        draws
    };
    // Each pick's pixel and what's on top there, or 0.
    let pixels = [
        ([8, 8], TOP),
        ([3, 3], FIRST),
        ([22, 4], MESH),
        ([30, 8], MESH),
        ([25, 8], HALVED),
        ([36, 16], BLENDED),
        ([24, 16], 0),
        ([50, 8], MODEL),
        ([60, 40], ODD),
        ([10, 36], CIRCLE),
        ([3, 29], 0),
        ([50, 30], LINE),
        ([50, 33], 0),
        ([64, 10], 0),
        ([10, 48], 0),
    ];
    let tag = |frame: u64, i: usize| frame * 100 + i as u64;
    let answers = |frame: u64, inside: bool| -> Vec<(u64, u64)> {
        let top = if frame.is_multiple_of(2) {
            FIRST
        } else {
            SECOND
        };
        let seen = |&(_, &([x, y], _)): &(usize, &([u32; 2], u64))| (x < 64 && y < 48) == inside;
        (pixels.iter().enumerate().filter(seen))
            .map(|(i, &(_, kind))| match kind {
                0 => (tag(frame, i), 0),
                ODD if frame.is_multiple_of(2) => (tag(frame, i), 0),
                TOP => (tag(frame, i), id(top, frame)),
                kind => (tag(frame, i), id(kind, frame)),
            })
            .collect()
    };
    // Everything drawable first.
    let first = scene(0, &mut stores.shaders);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &first);
    let mut answered = Vec::new();
    for frame in 1..=6 {
        let draws = scene(frame, &mut stores.shaders);
        let picks: Vec<PixelPick> = if [1, 2, 4].contains(&frame) {
            let pick = |(i, &(pixel, _)): (usize, &([u32; 2], u64))| PixelPick {
                tag: tag(frame, i),
                pixel,
            };
            pixels.iter().enumerate().map(pick).collect()
        } else {
            Vec::new()
        };
        let data = RenderData {
            picks: &picks,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        answered.push(renderer.picked().to_vec());
    }
    let expected = [
        answers(1, false),
        answers(2, false),
        answers(1, true),
        [answers(2, true), answers(4, false)].concat(),
        Vec::new(),
        answers(4, true),
    ];
    for (frame, (answered, expected)) in (1..).zip(answered.iter().zip(&expected)) {
        assert_eq!(answered, expected, "frame {frame}'s answers");
    }
    shut_down(renderer);
}

/// A view rendered at half its size samples textures at the level its own size would, on sprites
/// and on models of each alpha mode and glass, with and without a visibility buffer. Its canvas
/// samples as ever.
///
/// The texture is a checkerboard of single texels, black and white, a texel a pixel. Its next level
/// is gray all over. At half size, each pixel's middle is a white texel's, so the finest level
/// shows white where the next would show gray. Without lights, glass passes nothing, so it shows
/// its color as the others do.
pub(crate) fn a_scaled_view_samples_textures_as_at_its_own_size() {
    const WIDTH: u32 = 232;
    const HEIGHT: u32 = 48;
    let viewport = filling([WIDTH, HEIGHT]);
    // A unit a pixel.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let checker: Vec<u8> = (0..32 * 32)
        .flat_map(|i| {
            let shade = if (i % 32 + i / 32) % 2 == 0 { 255 } else { 0 };
            [shade, shade, shade, 255]
        })
        .collect();
    // 32 pixels a side, its top left `x` and 8.5 pixels from the view's.
    let placed = |x: f32| {
        let center = Vec3::new(
            x + 16.0 - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - 24.5,
            0.0,
        );
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(32.0, 32.0, 1.0))
    };
    // Each model shader draws one square: opaque, masked, blended and glass, by transmission.
    let looks = [
        (AlphaMode::Opaque, 0.0),
        (AlphaMode::Mask { cutoff: 0.5 }, 0.0),
        (AlphaMode::Blend, 0.0),
        (AlphaMode::Opaque, 0.8),
    ];
    let lefts = [72.5, 112.5, 152.5, 192.5];
    // Without a visibility buffer, models' meshlets draw by the model shaders' own pipelines.
    for visibility_buffer in [true, false] {
        let settings = Settings {
            visibility_buffer,
            ..settings(None)
        };
        let instance = harness::instance();
        let renderer = Renderer::headless_on(&instance, &settings, WIDTH, HEIGHT);
        let mut renderer = renderer.expect("a renderer");
        let mut stores = Stores::default();
        let checker = (stores.textures)
            .add("fine checker", [32, 32], &checker, Mipmaps::Averaged)
            .expect("a texture");
        let sprite = Sprite {
            texture: Some(checker),
            ..Sprite::default()
        };
        let square = model_square(&mut stores.meshes);
        let mut draws = Draws::default();
        draws.push_sprite(placed(8.5), sprite);
        for ((alpha, transmission), left) in looks.into_iter().zip(lefts) {
            let material = stores.materials.add(&Material {
                base_color_texture: Sampled::of(checker),
                alpha,
                transmission,
                ..Material::default()
            });
            let (materials, shaders) = (&stores.materials, &mut stores.shaders);
            let model = MeshDraw::with_material(square, material, materials, shaders);
            draws.push_draw(placed(left), &model, 0);
        }
        // Two texels a pixel, between them.
        let mut canvas = Draws::default();
        let at = Mat4::from_translation(Vec3::new(56.0, 24.0, 0.0));
        canvas.push_sprite(at * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0)), sprite);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for (render_scale, drawn) in [(1.0, [188, 188, 188, 255]), (0.5, [255; 4])] {
            for _ in 0..2 {
                let data = RenderData {
                    render_scale,
                    canvas: &canvas,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            let shown = frame_pixels(&mut renderer);
            let on_canvas = [188, 188, 188, 255];
            let models = lefts.map(|left| ([left as u32 + 16, 24], drawn));
            let others = [([24, 24], drawn), ([56, 24], on_canvas)];
            for (pixel, expected) in others.into_iter().chain(models) {
                let shown = pixel_at(&shown, WIDTH, pixel);
                assert!(
                    close(shown, expected),
                    "{pixel:?} at {render_scale}, visibility buffer {visibility_buffer}: {shown:?}, \
                     not {expected:?}"
                );
            }
        }
        shut_down(renderer);
    }
}

/// A view rendered at half its size and upscaled, against the same view at its own size.
///
/// - Within flat squares, it shows the same colors, without antialiasing and with TAA.
/// - The canvas draws at the view's own pixels: a sprite 5 pixels wide at an odd pixel keeps its
///   edges.
/// - Picks answer at the view's own pixels, without antialiasing and with TAA.
/// - Under TAA, an outline shows at the view's own pixels, as at its own size.
/// - The scale changing between frames remakes what's kept at the scaled size under validation.
pub(crate) fn a_scaled_view_upscales_under_its_canvas() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    const LEFT: u64 = 1 << 32;
    const RIGHT: u64 = 2 << 32;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    // A unit a pixel.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // In view pixels from its top left.
    let over = |[x0, y0]: [f32; 2], [x1, y1]: [f32; 2]| {
        let center = Vec3::new(
            (x0 + x1) / 2.0 - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - (y0 + y1) / 2.0,
            0.0,
        );
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(x1 - x0, y1 - y0, 1.0))
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let red = MeshDraw::new(square, flat, Vec4::new(0.8, 0.2, 0.1, 1.0));
    let blue = MeshDraw::new(square, flat, Vec4::new(0.1, 0.3, 0.9, 1.0));
    let mut draws = Draws::default();
    draws.push_draw(over([8.0, 8.0], [56.0, 88.0]), &red, LEFT);
    draws.push_draw(over([72.0, 8.0], [120.0, 88.0]), &blue, RIGHT);
    // Centered in canvas pixels from the view's bottom left: x 61 to 66, y 51 to 56 from the top.
    let mut canvas = Draws::default();
    let white = Sprite {
        color: Vec4::ONE,
        ..Sprite::default()
    };
    let at = Mat4::from_translation(Vec3::new(63.5, 42.5, 0.0));
    canvas.push_sprite(at * Mat4::from_scale(Vec3::new(5.0, 5.0, 1.0)), white);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let render = |renderer: &mut Renderer, stores: &mut Stores, scale, antialiasing, picks| {
        let data = RenderData {
            render_scale: scale,
            antialiasing,
            canvas: &canvas,
            picks,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
    };
    render(&mut renderer, &mut stores, 1.0, Antialiasing::None, &[]);
    let full = frame_pixels(&mut renderer);
    let inside = [[32, 48], [12, 12], [96, 48], [116, 84]];
    let white = [255; 4];
    for antialiasing in [Antialiasing::None, Antialiasing::Taa] {
        for scale in [0.75, 0.5, 1.0, 0.5] {
            for _ in 0..4 {
                render(&mut renderer, &mut stores, scale, antialiasing, &[]);
            }
        }
        let scaled = frame_pixels(&mut renderer);
        for pixel in inside {
            let [shown, expected] = [&scaled, &full].map(|frame| pixel_at(frame, WIDTH, pixel));
            assert!(
                close(shown, expected),
                "{antialiasing:?} at {pixel:?}: {shown:?}"
            );
        }
        for pixel in [[61, 51], [65, 55]] {
            let shown = pixel_at(&scaled, WIDTH, pixel);
            assert!(
                close(shown, white),
                "{antialiasing:?} at {pixel:?}: {shown:?}"
            );
        }
        for pixel in [[60, 53], [66, 53], [63, 50], [63, 56]] {
            let shown = pixel_at(&scaled, WIDTH, pixel);
            assert!(
                close(shown, CLEARED),
                "{antialiasing:?} at {pixel:?}: {shown:?}"
            );
        }
    }
    let picks = [
        ([12, 12], LEFT),
        ([119, 87], RIGHT),
        ([63, 53], 0),
        ([64, 4], 0),
    ];
    let asked: Vec<PixelPick> = (picks.iter().enumerate())
        .map(|(tag, &(pixel, _))| PixelPick {
            tag: tag as u64,
            pixel,
        })
        .collect();
    let expected: Vec<(u64, u64)> = (picks.iter().enumerate())
        .map(|(tag, &(_, id))| (tag as u64, id))
        .collect();
    for antialiasing in [Antialiasing::None, Antialiasing::Taa] {
        let mut answered = Vec::new();
        for frame in 0..3 {
            let asking = if frame == 0 { &asked[..] } else { &[] };
            render(&mut renderer, &mut stores, 0.5, antialiasing, asking);
            answered.extend_from_slice(renderer.picked());
        }
        assert_eq!(answered, expected, "{antialiasing:?}");
    }
    // The left square's outline, 2 pixels wide, at the view's own pixels under TAA's upscaling as
    // at its own size. Its edges lie between drawn pixels at either scale.
    let outline = Outline {
        ids: &[LEFT],
        color: Vec4::new(1.0, 0.35, 0.02, 1.0),
        width: 2.0,
    };
    let mut outlined = |scale| {
        for _ in 0..4 {
            let data = RenderData {
                render_scale: scale,
                antialiasing: Antialiasing::Taa,
                canvas: &canvas,
                outline: Some(outline),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let (full, half) = (outlined(1.0), outlined(0.5));
    let unoutlined = pixel_at(&full, WIDTH, [64, 4]);
    for pixel in [[6, 48], [7, 48], [57, 48], [32, 6], [32, 89]] {
        let [shown, expected] = [&half, &full].map(|frame| pixel_at(frame, WIDTH, pixel));
        assert!(
            close(shown, expected) && !close(shown, unoutlined),
            "the outline at {pixel:?} shows {shown:?} upscaled, not {expected:?}"
        );
    }
    for pixel in [[4, 48], [60, 48], [64, 48]] {
        let shown = pixel_at(&half, WIDTH, pixel);
        assert!(
            close(shown, CLEARED),
            "the outline reaches {pixel:?} upscaled: {shown:?}"
        );
    }
    shut_down(renderer);
}

/// A view drawn at half its size without TAA is sharpened as it's tonemapped, against its upscaled
/// colors shown in its place.
///
/// - Flat insides show as upscaled.
/// - The edges between grays get steeper: the Laplacian's energy grows by more than a quarter.
/// - No pixel leaves the range of the five round it as upscaled, so an edge gets no halo.
pub(crate) fn a_scaled_view_is_sharpened_within_its_neighbors() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    // A unit a pixel.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // In view pixels from its top left.
    let over = |[x0, y0]: [f32; 2], [x1, y1]: [f32; 2]| {
        let center = Vec3::new(
            (x0 + x1) / 2.0 - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - (y0 + y1) / 2.0,
            0.0,
        );
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(x1 - x0, y1 - y0, 1.0))
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = |level| MeshDraw::new(square, flat, Vec4::new(level, level, level, 1.0));
    let (light, dark) = (gray(0.45), gray(0.12));
    // A wide square, and bars 2 to 6 pixels wide, lighter and darker than the gray round them.
    let mut draws = Draws::default();
    draws.push_draw(over([8.0, 8.0], [40.0, 56.0]), &light, 0);
    for (i, width) in [2.0, 3.0, 4.0, 6.0].into_iter().enumerate() {
        let x = 48.0 + 11.0 * i as f32;
        draws.push_draw(over([x, 8.0], [x + width, 28.0]), &light, 0);
        draws.push_draw(over([x, 36.0], [x + width, 56.0]), &dark, 0);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frame = |view_mode| {
        for _ in 0..2 {
            let data = RenderData {
                clear_color: [0.25, 0.25, 0.25, 1.0],
                render_scale: 0.5,
                view_mode,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let sharpened = frame(None);
    let upscaled = frame(Some(ViewMode::Image("view upscaled")));
    for pixel in [[24, 32], [4, 4], [90, 60]] {
        let [shown, expected] = [&sharpened, &upscaled].map(|frame| pixel_at(frame, WIDTH, pixel));
        assert!(
            close(shown, expected),
            "the flat {pixel:?} shows {shown:?} sharpened, not {expected:?}"
        );
    }
    // Grays, so red stands for each channel. Pixels past the edges take the edge's.
    let at = |frame: &[u8], x: i32, y: i32| {
        let [x, y] = [x.clamp(0, WIDTH as i32 - 1), y.clamp(0, HEIGHT as i32 - 1)];
        i32::from(pixel_at(frame, WIDTH, [x as u32, y as u32])[0])
    };
    let mut energies = [0; 2];
    for y in 0..HEIGHT as i32 {
        for x in 0..WIDTH as i32 {
            let round = [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)];
            let (low, high) = (round.iter()).fold((i32::MAX, i32::MIN), |(low, high), (dx, dy)| {
                let level = at(&upscaled, x + dx, y + dy);
                (low.min(level), high.max(level))
            });
            let shown = at(&sharpened, x, y);
            assert!(
                low - 1 <= shown && shown <= high + 1,
                "({x}, {y}) shows {shown} sharpened, past the {low} to {high} round it upscaled"
            );
            for (frame, energy) in [&sharpened, &upscaled].into_iter().zip(&mut energies) {
                let laplacian = 4 * at(frame, x, y)
                    - (round[1..].iter())
                        .map(|(dx, dy)| at(frame, x + dx, y + dy))
                        .sum::<i32>();
                *energy += i64::from(laplacian * laplacian);
            }
        }
    }
    let [sharp, soft] = energies;
    assert!(
        sharp * 4 > soft * 5,
        "the Laplacian's energy is {sharp} sharpened and {soft} upscaled"
    );
    shut_down(renderer);
}

/// A frame that reads no picks still answers earlier ones.
///
/// Picks that frame asks wait for a frame that reads them. That frame answers the pick outside the
/// view at once. It answers the other pick two frames later, with what it drew.
pub(crate) fn picks_wait_through_frames_that_read_none() {
    let mut renderer = renderer(8, 8);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = MeshDraw::new(square(&mut stores.meshes), flat, Vec4::ONE);
    let viewpoint = Viewpoint::default();
    let pick = |tag, pixel| PixelPick { tag, pixel };
    let frames = [
        (vec![pick(1, [1, 1])], true, vec![]),
        (vec![pick(2, [3, 3]), pick(3, [8, 1])], false, vec![]),
        (vec![], false, vec![(1, 1)]),
        (vec![], true, vec![(3, 0)]),
        (vec![], true, vec![]),
        (vec![], true, vec![(2, 4)]),
    ];
    // The square drawable first.
    let mut first = Draws::default();
    first.push_draw(Mat4::from_scale(Vec3::splat(2.0)), &square, 0);
    settle(
        &mut renderer,
        &mut stores,
        filling([8, 8]),
        viewpoint,
        &first,
    );
    for (frame, (picks, read_picks, expected)) in (1..).zip(frames) {
        let mut draws = Draws::default();
        draws.push_draw(Mat4::from_scale(Vec3::splat(2.0)), &square, frame);
        let data = RenderData {
            picks: &picks,
            read_picks,
            ..stores.data(filling([8, 8]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        assert_eq!(renderer.picked(), expected, "frame {frame}'s answers");
    }
    shut_down(renderer);
}

/// Picks along the grid's X axis answer the square the grid is drawn over, at the square's depth.
///
/// The grid is only for seeing by, so it leaves the IDs under it.
pub(crate) fn picks_see_through_the_grid() {
    const SIZE: u32 = 32;
    const SQUARE: u64 = 7;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let blue = Vec4::new(0.2, 0.3, 0.8, 1.0);
    let square = MeshDraw::new(square(&mut stores.meshes), flat, blue);
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: SIZE as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let over_view = Mat4::from_cols(
        Vec4::new(2.0 * SIZE as f32, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 2.0 * SIZE as f32, 0.0, 0.0),
        Vec4::Z,
        Vec4::W,
    );
    let grid = Grid {
        first: Vec3::new(0.8, 0.1, 0.1),
        first_center: 0.0,
        second: Vec3::new(0.1, 0.7, 0.1),
        second_center: 0.0,
        eye: Vec3::NEG_Z,
        coarsest: 3.0,
        normal: Vec3::Z,
        lines: GridLines::Crisp,
    };
    let mut draws = Draws::default();
    draws.push_draw(Mat4::from_scale(Vec3::splat(SIZE as f32)), &square, SQUARE);
    draws.push_grid(&mut stores.meshes, &mut stores.shaders, over_view, grid);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let rows = [SIZE / 2 - 1, SIZE / 2];
    let picks: Vec<PixelPick> = (rows.iter())
        .flat_map(|&y| (0..SIZE).map(move |x| [x, y]))
        .enumerate()
        .map(|(tag, pixel)| PixelPick {
            tag: tag as u64,
            pixel,
        })
        .collect();
    let data = RenderData {
        picks: &picks,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    // The axis shows on one of its two rows, away from the major lines.
    let plain = pixel_at(&frame, SIZE, [8, 8]);
    assert!(
        (rows.iter()).any(|&y| !close(pixel_at(&frame, SIZE, [8, y]), plain)),
        "the grid's X axis draws over the square"
    );
    // Answered once their frame is done.
    let mut answered = renderer.picked().to_vec();
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        answered.extend_from_slice(renderer.picked());
    }
    let expected: Vec<_> = (0..picks.len() as u64).map(|tag| (tag, SQUARE)).collect();
    assert_eq!(answered, expected, "the picks along the grid's X axis");
    shut_down(renderer);
}

/// A view painted by a `ViewCallback` between two of the UI's rects, against its reference.
///
/// The callback's clip cuts the view and its outline. Thousands of pixels change if the view also
/// shows at `data.viewport`'s origin, shows unclipped, or shows over the later rect. A view of no
/// area draws only the UI.
pub(crate) fn a_view_in_the_ui_matches_its_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let colored = (stores.shaders)
        .add::<[f32; 7], ()>("vertex color", &shader("vertex_color.slang"), Blend::Opaque)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let corner = |[x, y, z]: [f32; 3], [r, g, b, a]: [f32; 4]| [x, y, z, r, g, b, a];
    let vertices = [
        corner([0.0, 0.5, 0.0], [1.0, 0.0, 0.0, 1.0]),
        corner([0.5, -0.5, 0.0], [0.0, 1.0, 0.0, 1.0]),
        corner([-0.5, -0.5, 0.0], [0.0, 0.0, 1.0, 1.0]),
    ];
    let triangle = (stores.meshes)
        .add("triangle", &vertices, &[0, 1, 2])
        .expect("a mesh");
    let mut draws = Draws::default();
    let blue = Vec4::new(0.2, 0.3, 0.8, 1.0);
    draws.push(square, flat, Mat4::from_scale(Vec3::splat(10.0)), blue);
    draws.push(triangle, colored, Mat4::from_scale(Vec3::splat(3.0)), ());
    // Across the clip's right edge.
    let yellow = Sprite {
        color: Vec4::new(0.9, 0.8, 0.2, 1.0),
        ..Sprite::default()
    };
    let across = Mat4::from_translation(Vec3::new(2.0, 0.5, 0.0));
    draws.extend_sprites([(across, yellow, 7)].into_iter());
    let outline = Outline {
        ids: &[7],
        color: Vec4::new(1.0, 0.35, 0.02, 1.0),
        width: 3.0,
    };

    let egui = egui::Context::default();
    let rect = |[x0, y0]: [f32; 2], [x1, y1]: [f32; 2]| {
        egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
    };
    let input = egui::RawInput {
        screen_rect: Some(rect([0.0, 0.0], [WIDTH as f32, HEIGHT as f32])),
        ..Default::default()
    };
    let mut output = egui.run_ui(input, |ui| {
        let painter = ui.painter();
        let red = egui::Color32::from_rgb(200, 60, 60);
        painter.rect_filled(rect([8.0, 8.0], [208.0, 128.0]), 0.0, red);
        // A point a pixel.
        let clipped = painter.with_clip_rect(rect([40.0, 30.0], [240.0, 170.0]));
        clipped.add(egui::PaintCallback {
            rect: rect([40.0, 20.0], [280.0, 180.0]),
            callback: Arc::new(ViewCallback),
        });
        let green = egui::Color32::from_rgb(60, 200, 60);
        painter.rect_filled(rect([120.0, 80.0], [180.0, 120.0]), 4.0, green);
    });
    let primitives = egui.tessellate(output.shapes, output.pixels_per_point);
    // Settled without the UI, because the UI's texture changes come only once.
    settle(
        &mut renderer,
        &mut stores,
        filling([240, 160]),
        viewpoint,
        &draws,
    );
    for size in [[240, 160], [0, 0]] {
        let ui = EguiFrame {
            primitives: &primitives,
            textures: &mut output.textures_delta,
            pixels_per_point: output.pixels_per_point,
        };
        let data = RenderData {
            outline: Some(outline),
            ..stores.data(filling(size), viewpoint, &draws)
        };
        assert!(
            renderer.render_with_ui(data, ui, &mut []).expect("a frame"),
            "an offscreen image can always be rendered into"
        );
        let pixels = (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back");
        if size == [0, 0] {
            // The clear color in the callback's clip; red in the red rect.
            let pixel = |x: u32, y: u32| {
                let at = ((y * WIDTH + x) * 4) as usize;
                [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
            };
            for (x, y, want) in [(220, 150, [39, 48, 63, 255]), (100, 50, [200, 60, 60, 255])] {
                let got = pixel(x, y);
                let close = got.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 1);
                assert!(close, "at ({x}, {y}), {got:?} rather than {want:?}");
            }
        } else {
            compare("view_in_ui", WIDTH, HEIGHT, &pixels);
        }
    }
    shut_down(renderer);
}

/// A shader shows the frame's data: the camera's position left, time and exposure right.
///
/// While adapting, the exposure is the first frame's metering, two frames later.
pub(crate) fn shaders_read_the_frames_data() {
    const SIZE: u32 = 16;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let shader = (stores.shaders)
        .add::<[f32; 3], Vec4>("frame data", &shader("frame_data.slang"), Blend::Opaque)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    // Custom shaders are unlit and excluded from auto-exposure metering, so place a lit surface
    // behind a middle band of `frame_data` so auto-exposure has lit pixels to adapt to.
    stores.lights = vec![RenderLight {
        color: Vec3::splat(PI),
        ..sun(Vec3::NEG_Z, None)
    }];
    let lit_square = model_square(&mut stores.meshes);
    let lit_mat = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    });
    let lit_draw =
        MeshDraw::with_material(lit_square, lit_mat, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let band = Mat4::from_translation(Vec3::new(0.1, 0.2, 0.0))
        * Mat4::from_scale(Vec3::new(100.0, 0.5, 1.0));
    draws.push(square, shader, band, Vec4::ZERO);
    let backdrop =
        Mat4::from_translation(Vec3::new(0.1, 0.2, -0.5)) * Mat4::from_scale(Vec3::splat(100.0));
    draws.push_draw(backdrop, &lit_draw, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.1, 0.2, 0.3),
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        time: 0.4,
        exposure: 0.6,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    for (pixel, [r, g, b]) in [([4, 8], [0.1, 0.2, 0.3]), ([12, 8], [0.4, 0.6, 0.0])] {
        let expected = [encoded(r), encoded(g), encoded(b), 255];
        let got = pixel_at(&frame, SIZE, pixel);
        assert!(
            close(got, expected),
            "{got:?} at {pixel:?}, not {expected:?}"
        );
    }
    // The first two frames before a metering comes back, the third after.
    for i in 0..3 {
        let data = RenderData {
            time: 0.4,
            exposure: 0.6,
            auto_exposure: Some(AutoExposure::default()),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let exposure = renderer.exposure();
        let moved = (exposure / 0.6 - 1.0).abs();
        assert!(
            if i < 2 { moved < 1e-5 } else { moved > 0.5 },
            "frame {i} exposed at {exposure}"
        );
        let expected = [encoded(0.4), encoded(exposure), encoded(0.0), 255];
        let got = pixel_at(&frame_pixels(&mut renderer), SIZE, [12, 8]);
        assert!(close(got, expected), "{got:?}, not {expected:?}");
    }
    shut_down(renderer);
}

/// A frame that asks reads its offset view back as it shows; one that doesn't reads nothing. A
/// frame into an offscreen image of another size fills it with the view.
pub(crate) fn views_read_back_as_they_render() {
    let mut renderer = renderer(64, 48);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    draws.push(square, flat, Mat4::IDENTITY, Vec4::new(1.0, 0.5, 0.0, 1.0));
    let viewpoint = Viewpoint::default();
    let viewport = Viewport {
        origin: [8, 4],
        size: [40, 30],
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for read_view in [true, false] {
        let data = RenderData {
            read_view,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let shown = region(&frame, 64, viewport.origin, viewport.size);
        let orange = |&[r, g, b, _]: &[u8; 4]| r > 240 && (150..220).contains(&g) && b < 20;
        assert!(
            shown.as_chunks::<4>().0.iter().any(orange),
            "the square shows"
        );
        let read = view_read(&renderer);
        assert_eq!(read, read_view.then_some((viewport.size, shown)));
    }
    // A probe reads one texel of the same offset view. The next ordinary read is full-sized.
    for at in [[20, 15], [39, 29]] {
        let data = RenderData {
            read_view: true,
            ..stores.data(viewport, viewpoint, &draws)
        };
        let ui = EguiFrame {
            primitives: &[],
            textures: &mut Default::default(),
            pixels_per_point: 1.0,
        };
        assert!(
            renderer
                .render_with_ui_and_probe(data, ui, &mut [], None, Some(at))
                .unwrap()
        );
        let frame = frame_pixels(&mut renderer);
        let origin = [viewport.origin[0] + at[0], viewport.origin[1] + at[1]];
        assert_eq!(
            view_read(&renderer),
            Some(([1, 1], region(&frame, 64, origin, [1, 1])))
        );
    }
    renderer.resize(32, 16);
    let data = RenderData {
        read_view: true,
        ..stores.data(filling([32, 16]), viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    assert_eq!(
        frame.len(),
        32 * 16 * 4,
        "the frame's image is the new size"
    );
    assert_eq!(view_read(&renderer), Some(([32, 16], frame)));
    shut_down(renderer);
}

/// Pixels show in the view as far as they reach, and the rest is clear.
///
/// This holds for pixels new, again, larger than the view, and again at a size no frame wrote. The
/// last shows nothing. Draws don't show.
pub(crate) fn pixels_show_in_the_view() {
    let mut renderer = renderer(48, 32);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let huge = Mat4::from_scale(Vec3::splat(100.0));
    draws.push(square, flat, huge, Vec4::new(1.0, 1.0, 1.0, 1.0));
    let viewport = filling([48, 32]);
    let viewpoint = Viewpoint::default();
    let nothing = Draws::default();
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &nothing));
    let clear = frame_pixels(&mut renderer);
    // Each pixel its own, so that a pixel out of its place shows.
    let pattern = |[width, height]: [u32; 2]| -> Vec<u8> {
        let pixel = |i: u32| [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
        (0..width * height).flat_map(pixel).collect()
    };
    let small = pattern([16, 8]);
    let large = pattern([64, 40]);
    for (size, bytes) in [
        ([16, 8], Some(&small[..])),
        ([16, 8], None),
        ([64, 40], Some(&large[..])),
        ([20, 10], None),
    ] {
        let data = RenderData {
            pixels: Some(Pixels {
                size,
                bytes,
                at: [0, 0],
                shown: size,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let expected = match size {
            [16, 8] => {
                let mut expected = clear.clone();
                for y in 0..8 {
                    let at = (y * 48 * 4) as usize;
                    let row = (y * 16 * 4) as usize;
                    expected[at..at + 64].copy_from_slice(&small[row..row + 64]);
                }
                expected
            }
            [64, 40] => region(&large, 64, [0, 0], [48, 32]),
            _ => clear.clone(),
        };
        let off = (frame.iter().zip(&expected)).filter(|&(&a, &b)| a.abs_diff(b) > 1);
        assert_eq!(
            off.count(),
            0,
            "{size:?} pixels, {}",
            bytes.map_or("again", |_| "new")
        );
    }
    shut_down(renderer);
}

/// Placed pixels show moved and scaled, cut off at the view's edges, and the rest is clear.
///
/// Moved at their own size, each pixel is its own exactly, also past the view's top left. Scaled,
/// a flat color fills the rect it's placed in.
pub(crate) fn placed_pixels_show_moved_and_scaled() {
    let mut renderer = renderer(48, 32);
    let mut stores = Stores::default();
    let viewport = filling([48, 32]);
    let viewpoint = Viewpoint::default();
    let nothing = Draws::default();
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &nothing));
    let clear = frame_pixels(&mut renderer);
    let pixel = |i: u32| [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
    let pattern: Vec<u8> = (0..16 * 8).flat_map(pixel).collect();
    let flat: Vec<u8> = [200, 40, 90, 255].repeat(4 * 2);
    // Each case's bytes, size, top left and size shown.
    type Case<'a> = (&'a [u8], [u32; 2], [i32; 2], [u32; 2]);
    let cases: [Case; 3] = [
        (&pattern, [16, 8], [20, 10], [16, 8]),
        (&pattern, [16, 8], [-3, -2], [16, 8]),
        (&flat, [4, 2], [40, 6], [12, 6]),
    ];
    for (bytes, size, at, shown) in cases {
        let data = RenderData {
            pixels: Some(Pixels {
                size,
                bytes: Some(bytes),
                at,
                shown,
            }),
            ..stores.data(viewport, viewpoint, &nothing)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let mut expected = clear.clone();
        for y in 0..32_i32 {
            for x in 0..48_i32 {
                let [u, v] = [x - at[0], y - at[1]];
                if u < 0 || v < 0 || u >= shown[0] as i32 || v >= shown[1] as i32 {
                    continue;
                }
                // At their own size, texel for pixel; scaled, the color is flat.
                let texel = if shown == size {
                    (v as u32 * size[0] + u as u32) as usize * 4
                } else {
                    0
                };
                let at = (y as usize * 48 + x as usize) * 4;
                expected[at..at + 4].copy_from_slice(&bytes[texel..texel + 4]);
            }
        }
        let off = (frame.iter().zip(&expected)).filter(|&(&a, &b)| a.abs_diff(b) > 1);
        assert_eq!(off.count(), 0, "{size:?} pixels at {at:?}, shown {shown:?}");
    }
    shut_down(renderer);
}

/// What [`replaced_shaders_draw_from_the_next_frame`] writes as its shader, in the color `COLOR`
/// stands for, of no entity.
const REPLACED: &str = r#"
struct Vertex {
    float3 position;
};

struct Push {
    float4x4 clip_from_world;
    Vertex* vertices;
    float4x4* transforms;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

[shader("vertex")]
float4 vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID)
    : SV_Position {
    float4 world = mul(push.transforms[instance], float4(push.vertices[index].position, 1.0));
    return mul(push.clip_from_world, world);
}

struct Targets {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
};

[shader("fragment")]
Targets fragment_main() {
    Targets out;
    out.color = COLOR;
    out.id = uint2(0, 0);
    return out;
}
"#;

/// A shader rewritten from red to green replaces its pipeline.
///
/// Earlier frames may still use the old pipeline. The next frame draws green, and validation sees
/// the old pipeline destroyed only once the GPU is done.
pub(crate) fn replaced_shaders_draw_from_the_next_frame() {
    const SIZE: u32 = 16;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("replaced-{}.slang", std::process::id()));
    let write = |color: &str| fs::write(&path, REPLACED.replace("COLOR", color));
    write("float4(1.0, 0.0, 0.0, 1.0)").expect("the shader's file");
    let shader = (stores.shaders)
        .add::<[f32; 3], ()>("replaced", &path, Blend::Opaque)
        .expect("a shader");
    let corners = [
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let mut draws = Draws::default();
    draws.push(square, shader, Mat4::IDENTITY, ());
    let viewpoint = Viewpoint::default();
    let center = |renderer: &mut Renderer| pixel_at(&frame_pixels(renderer), SIZE, [SIZE / 2; 2]);
    // The square drawable first.
    settle(
        &mut renderer,
        &mut stores,
        filling([SIZE, SIZE]),
        viewpoint,
        &draws,
    );
    for frame in 0..6 {
        if frame == 3 {
            write("float4(0.0, 1.0, 0.0, 1.0)").expect("the shader's file");
            let compiled = stores.shaders.sources()[0].compile();
            (stores.shaders).replace(compiled.expect("the shader compiles again"));
        }
        let data = stores.data(filling([SIZE, SIZE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        // Reading back waits for the GPU, so not between the first frame and the replacement.
        match frame {
            0 => assert_eq!(center(&mut renderer), [255, 0, 0, 255], "red"),
            3 | 5 => assert_eq!(center(&mut renderer), [0, 255, 0, 255], "green"),
            _ => {}
        }
    }
    shut_down(renderer);
    let _ = fs::remove_file(&path);
}

/// A frame fills a pipeline cache, and a renderer started from the cache renders alike.
///
/// Validation stays silent. lavapipe's cache is a stub that holds nothing (Mesa's
/// lvp_pipeline_cache.c), so there the cache isn't seen to fill.
pub(crate) fn pipelines_go_through_the_cache() {
    const SIZE: u32 = 16;
    let cached = |data: &[u8]| {
        let settings = Settings {
            pipeline_cache: Some(data),
            ..settings(None)
        };
        Renderer::headless(vulkan(), &settings, SIZE, SIZE).expect("a renderer")
    };
    // A triangle, which takes a pipeline of its own.
    let frame = |renderer: &mut Renderer| {
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let corners = [[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.0, 0.5, 0.0]];
        let triangle = (stores.meshes)
            .add("triangle", &corners, &[0, 1, 2])
            .expect("a mesh");
        let mut draws = Draws::default();
        let orange = Vec4::new(0.9, 0.4, 0.1, 1.0);
        draws.push(triangle, flat, Mat4::IDENTITY, orange);
        settle(
            renderer,
            &mut stores,
            filling([SIZE, SIZE]),
            Viewpoint::default(),
            &draws,
        );
        frame_pixels(renderer)
    };
    let mut first = cached(&[]);
    let made = first.pipeline_cache().expect("the cache's data");
    let made = made.expect("a cache");
    let pixels = frame(&mut first);
    let filled = first.pipeline_cache().expect("the cache's data");
    let filled = filled.expect("a cache");
    if !first.gpu_name().contains("llvmpipe") {
        assert!(
            filled.len() > made.len(),
            "the cache holds {} bytes once the triangle's pipeline is made, as it did before",
            filled.len()
        );
    }
    let mut second = cached(&filled);
    assert_eq!(frame(&mut second), pixels);
    if !second.gpu_name().contains("llvmpipe") {
        assert!(
            first.pipeline_cache_grew(),
            "the triangle's pipeline is new"
        );
        assert!(!second.pipeline_cache_grew(), "the cache held every one");
    }
    shut_down(first);
    shut_down(second);
}

/// Once frames load nothing, pipelines are made ahead of what play shows next. So the first sprite,
/// circle, line and panel of a run add nothing to the pipeline cache, in the world or on the canvas,
/// nor does the first cut-out sprite to stand by a model under ambient occlusion, or the first lamp
/// that has a size.
///
/// lavapipe's cache holds nothing, as [`pipelines_go_through_the_cache`] says.
pub(crate) fn what_shows_next_has_its_pipelines_made() {
    const SIZE: u32 = 16;
    let settings = Settings {
        pipeline_cache: Some(&[]),
        ..settings(None)
    };
    let mut renderer = Renderer::headless(vulkan(), &settings, SIZE, SIZE).expect("a renderer");
    if renderer.gpu_name().contains("llvmpipe") {
        shut_down(renderer);
        return;
    }
    let mut stores = Stores::default();
    stores.sky = Some(SkyImage {
        texture: sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]),
        luminance: 1.0,
        rotation: 0.0,
    });
    stores.ambient_occlusion = Some(AmbientOcclusion::default());
    let cut = CUT_MESHLETS.swap(true, Ordering::Relaxed);
    let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
    CUT_MESHLETS.store(cut, Ordering::Relaxed);
    let gray = stores.materials.add(&Material::default());
    let ball = MeshDraw::with_material(ball, gray, &stores.materials, &mut stores.shaders);
    let mut balls = Draws::default();
    balls.push_draw(Mat4::IDENTITY, &ball, 0);
    let view = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
    };
    settle(&mut renderer, &mut stores, view, viewpoint, &balls);
    let started = Instant::now();
    let mut frames = 0;
    while frames < 40 || renderer.makes_ahead() {
        render_without_ui(&mut renderer, stores.data(view, viewpoint, &balls));
        frames += 1;
        assert!(started.elapsed() < Duration::from_secs(60), "still making");
    }
    let held = |renderer: &Renderer| {
        let data = renderer.pipeline_cache().expect("the cache's data");
        data.expect("a cache").len()
    };
    let ahead = held(&renderer);

    let shaders = &mut stores.shaders;
    let mut flat = || {
        let mut draws = Draws::default();
        draws.push_sprite(Mat4::IDENTITY, Sprite::default());
        draws.push_circle(shaders, Mat4::IDENTITY, Circle::default());
        draws.push_panel(shaders, Mat4::IDENTITY, &Panel::default());
        draws
    };
    let (mut draws, canvas) = (flat(), flat());
    let line = Line {
        from: Vec3::ZERO,
        to: Vec3::X,
        color: Vec4::ONE,
        width: 2.0,
    };
    draws.push_line(shaders, Mat4::IDENTITY, line, 0);
    draws.push_draw(Mat4::IDENTITY, &ball, 0);
    let standing = Sprite {
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let lamp = RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(0.0, 3.0, 2.0),
        size: 0.1,
        ..sun(Vec3::NEG_Y, Some(20.0))
    };
    let cut = Some((Mat4::IDENTITY, standing, 1, None));
    for (cut, lamp) in [(None, None), (cut, None), (None, Some(lamp))] {
        draws.extend_cut_sprites(&mut stores.shaders, cut.into_iter());
        stores.lights.extend(lamp);
        let data = RenderData {
            canvas: &canvas,
            ..stores.data(view, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        assert_eq!(held(&renderer), ahead, "a pipeline wasn't made ahead");
    }
    shut_down(renderer);
}

/// Engine shaders whose pipelines the renderer makes at its start draw as those a frame makes.
///
/// The frame brings them in another order than the start named them, with a game's shader among
/// them, and one the start made never comes.
pub(crate) fn pipelines_made_at_the_start_draw_alike() {
    const SIZE: u32 = 48;
    let drawn = |shaders: &[&str]| {
        let settings = Settings {
            shaders,
            ..settings(None)
        };
        let mut renderer =
            Renderer::headless_on(&harness::instance(), &settings, SIZE, SIZE).expect("a renderer");
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let flat = flat_shader(&mut stores.shaders);
        let triangle = [[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.0, 0.5, 0.0]];
        let triangle = (stores.meshes)
            .add("triangle", &triangle, &[0, 1, 2])
            .expect("a mesh");
        let mut draws = Draws::default();
        let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
        let modes = [
            AlphaMode::Blend,
            AlphaMode::Opaque,
            AlphaMode::Mask { cutoff: 0.5 },
        ];
        for (alpha, x) in modes.into_iter().zip([-1.0, 0.0, 1.0]) {
            let material = stores.materials.add(&Material {
                base_color: Vec4::new(0.9, 0.5, 0.2, 0.7),
                alpha,
                unlit: true,
                ..Material::default()
            });
            let (materials, shaders) = (&stores.materials, &mut stores.shaders);
            let draw = MeshDraw::with_material(square, material, materials, shaders);
            draws.push_draw(at(x, 0.5), &draw, 0);
        }
        draws.push(
            triangle,
            flat,
            at(-0.5, -0.5),
            Vec4::new(0.1, 0.4, 0.9, 1.0),
        );
        draws.push_sprite(at(0.5, -0.5), Sprite::default());
        let viewpoint = Viewpoint {
            projection: Projection::Orthographic {
                height: 3.0,
                near: -1.0,
                far: 1.0,
            },
            ..Viewpoint::default()
        };
        settle(
            &mut renderer,
            &mut stores,
            filling([SIZE, SIZE]),
            viewpoint,
            &draws,
        );
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let late = drawn(&[]);
    let (pixels, _) = late.as_chunks::<4>();
    assert!(pixels.iter().any(|&pixel| pixel != pixels[0]), "drawn");
    let early = drawn(&["panel", "model", "model masked", "model blended"]);
    assert!(early == late, "the frames differ");
}

/// A renderer that waits for nothing draws a material with layers by the plain shader at first,
/// saying that pipelines are on their way. Once they're made, it draws as one that waited for them.
///
/// The balls draw from the visibility buffer; by indices over their own depth, with holes, for which
/// the opaque shader stands in too; and by indices as they blend.
pub(crate) fn layers_draw_plain_until_their_pipelines_are_made() {
    const SIZE: u32 = 64;
    const LONGEST: Duration = Duration::from_secs(60);
    let drawn = |stand_in_after: Duration| {
        let settings = Settings {
            stand_in_after: Some(stand_in_after),
            ..settings(None)
        };
        let mut renderer =
            Renderer::headless_on(&harness::instance(), &settings, SIZE, SIZE).expect("a renderer");
        let mut stores = Stores::default();
        stores.shaders.add_model_shaders();
        stores.lights.push(sun(Vec3::new(0.0, -0.4, -1.0), None));
        stores.sky = Some(SkyImage {
            texture: sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]),
            luminance: 0.2,
            rotation: 0.0,
        });
        // Its depth draws first, and it's too weak for its noise to show.
        stores.ambient_occlusion = Some(AmbientOcclusion {
            strength: 0.01,
            ..AmbientOcclusion::default()
        });
        let texels: Vec<u8> = (0..64)
            .flat_map(|i| [255, 255, 255, if (i + i / 8) % 2 == 0 { 255 } else { 0 }])
            .collect();
        let holed = (stores.textures).add("holed", [8, 8], &texels, Mipmaps::None);
        let holed = holed.expect("a texture");
        let mut ball = |meshlets: bool| {
            let cut = CUT_MESHLETS.swap(meshlets, Ordering::Relaxed);
            let ball = sphere(&mut stores.meshes, 0.6, 24, 48);
            CUT_MESHLETS.store(cut, Ordering::Relaxed);
            ball
        };
        let balls = [
            (ball(true), AlphaMode::Opaque, None, -1.3),
            (
                ball(false),
                AlphaMode::Mask { cutoff: 0.5 },
                Some(holed),
                0.0,
            ),
            (ball(false), AlphaMode::Blend, None, 1.3),
        ];
        let mut balls = |clearcoat: Option<Clearcoat>| {
            let mut draws = Draws::default();
            for (ball, alpha, texture, x) in balls {
                let material = stores.materials.add(&Material {
                    base_color: Vec4::new(0.8, 0.1, 0.1, 0.9),
                    base_color_texture: texture.map_or(Sampled::WHITE, Sampled::of),
                    alpha,
                    workflow: metallic(0.0, 0.8),
                    clearcoat,
                    ..Material::default()
                });
                let (materials, shaders) = (&stores.materials, &mut stores.shaders);
                let draw = MeshDraw::with_material(ball, material, materials, shaders);
                draws.push_draw(Mat4::from_translation(Vec3::X * x), &draw, 0);
            }
            draws
        };
        let (plain, coated) = (balls(None), balls(Some(Clearcoat::default())));
        let view = filling([SIZE, SIZE]);
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 0.0, 5.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: 0.9,
                near: 0.1,
            },
        };
        let mut draw = |draws: &Draws, until_streamed: bool| {
            let started = Instant::now();
            loop {
                render_without_ui(&mut renderer, stores.data(view, viewpoint, draws));
                if !until_streamed || renderer.streaming().is_empty() {
                    break;
                }
                assert!(started.elapsed() < LONGEST, "{:?}", renderer.streaming());
            }
            (frame_pixels(&mut renderer), renderer.streaming().pipelines)
        };
        // The sky shows only in the frame after its texture is there.
        draw(&plain, true);
        let (plain, _) = draw(&plain, true);
        let (first, making) = draw(&coated, false);
        let (last, _) = draw(&coated, true);
        shut_down(renderer);
        (plain, first, making, last)
    };
    let (plain, coated, making, _) = drawn(LONGEST);
    assert_eq!(making, 0, "a frame that waits leaves nothing to make");
    assert!(apart(&plain, &coated) > 40, "the coat shows");
    let (_, first, making, last) = drawn(Duration::ZERO);
    assert!(making > 0, "the first frame says what it lacks");
    let (first, last) = (apart(&first, &plain), apart(&last, &coated));
    assert!(first <= 1, "the first frame is {first} from plain");
    assert!(last <= 1, "the last is {last} from coated");
}

/// A renderer asked to capture doesn't start without RenderDoc's layer.
///
/// The tests turn that layer off with every implicit layer.
pub(crate) fn capturing_needs_renderdoc() {
    let settings = Settings {
        capture: NonZeroU64::new(1),
        ..settings(None)
    };
    let error = (Renderer::headless(vulkan(), &settings, 16, 16).err())
        .expect("a renderer that can't capture doesn't start");
    assert_eq!(error.code(), codes::RENDERER_NO_RENDERDOC, "{error:#}");
}

/// Forward opaque draws share `"view depth"` with `EQUAL` compare instead of allocating separate
/// `"opaque depth"` and `"opaque motion"` targets, while discarding custom opaque shaders skip the
/// prepass and masked scaled views match their `SCALED` depth prepass.
pub(crate) fn forward_equal_depth_reuse_shares_depth_and_handles_discards() {
    const SIZE: u32 = 64;
    let has_image =
        |renderer: &Renderer, name: &str| renderer.images().iter().any(|image| image.name == name);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 3.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);

    // 1. DepthFirst (`visibility_buffer: false` + AO + reflections) shares `"view depth"` and
    // `"view motion"`, with no `"opaque depth"` or `"opaque motion"` targets, including at
    // `render_scale = 0.75` with `model_masked`.
    {
        let depth_first = Settings {
            visibility_buffer: false,
            ..settings(None)
        };
        let mut renderer = Renderer::headless_on(&harness::instance(), &depth_first, SIZE, SIZE)
            .expect("a renderer");
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.4; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.ambient_occlusion = Some(AmbientOcclusion::default());
        stores.reflections = Some(Reflections::default());
        let cutout = [
            [255, 64, 64, 255],
            [64, 64, 64, 20],
            [255, 64, 64, 255],
            [64, 64, 64, 20],
        ];
        let cutout = stores
            .textures
            .add("cutout", [2, 2], cutout.as_flattened(), Mipmaps::None)
            .expect("a texture");
        let square = model_square(&mut stores.meshes);
        let back_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.1, 0.2, 0.85, 1.0),
            unlit: true,
            ..Material::default()
        });
        let masked_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            base_color_texture: Sampled {
                texture: cutout,
                nearest: true,
                wrap: Wrap::Clamp,
            },
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            unlit: true,
            ..Material::default()
        });
        let back =
            MeshDraw::with_material(square, back_mat, &stores.materials, &mut stores.shaders);
        let masked =
            MeshDraw::with_material(square, masked_mat, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 0.0, -1.0)) * Mat4::from_scale(Vec3::splat(4.0)),
            &back,
            0,
        );
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 0.0, 0.5)) * Mat4::from_scale(Vec3::splat(2.0)),
            &masked,
            0,
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..3 {
            let data = RenderData {
                list_images: true,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        assert!(has_image(&renderer, "view depth"));
        assert!(has_image(&renderer, "opaque normals"));
        assert!(!has_image(&renderer, "opaque depth"));
        assert!(!has_image(&renderer, "opaque motion"));

        // Scaled masked pass exercises `DepthScaled`, `NormalsScaled`, and `ShadedEqualScaled`.
        for _ in 0..2 {
            let data = RenderData {
                render_scale: 0.75,
                list_images: true,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        assert!(!has_image(&renderer, "opaque depth"));
        assert!(!has_image(&renderer, "opaque motion"));
        let scaled = frame_pixels(&mut renderer);
        let left = pixel_at(&scaled, SIZE, [SIZE / 3, SIZE / 2]);
        let right = pixel_at(&scaled, SIZE, [2 * SIZE / 3, SIZE / 2]);
        assert!(
            left[0] > 180 && left[2] < 140,
            "masked solid left: {left:?}"
        );
        assert!(
            right[2] > 180 && right[0] < 140,
            "masked transparent right shows blue back: {right:?}"
        );
        shut_down(renderer);
    }

    // 2. Pure meshlet Visibility (`visibility_buffer: true` + AO + reflections) also has no
    // `"opaque depth"` or `"opaque motion"` targets.
    {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.4; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.ambient_occlusion = Some(AmbientOcclusion::default());
        stores.reflections = Some(Reflections::default());
        let (verts, idx) = sphere_of(0.8, 16, 32);
        let mut packed = ModelMesh::pack("ball", &verts, idx, Vec::new()).expect("packed");
        cut_meshlets(&mut packed);
        let ball = stores.meshes.add_model("ball", &packed).expect("a mesh");
        let mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
            workflow: metallic(0.0, 0.2),
            ..Material::default()
        });
        let draw = MeshDraw::with_material(ball, mat, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(Mat4::IDENTITY, &draw, 0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..3 {
            let data = RenderData {
                list_images: true,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        assert!(has_image(&renderer, "view visibility"));
        assert!(has_image(&renderer, "view depth"));
        assert!(has_image(&renderer, "view normals"));
        assert!(!has_image(&renderer, "opaque depth"));
        assert!(!has_image(&renderer, "opaque motion"));
        assert!(!has_image(&renderer, "opaque normals"));
        shut_down(renderer);
    }

    // 3. Custom discarding opaque shader (without a shadow cutout) skips the early depth prepass
    // and draws with `GREATER_OR_EQUAL` + depth write so background shows through its center hole
    // in either draw order.
    {
        let shader_path = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("discard_hole-{}.slang", std::process::id()));
        fs::write(
            &shader_path,
            r#"
struct Vertex { float3 position; };
struct Params { float4 color; };
struct Push {
    float4x4 clip_from_world;
    Vertex* vertices;
    float4x4* transforms;
    uint2* ids;
    Params* params;
};
[[vk::push_constant]] ConstantBuffer<Push> push;
struct Varyings {
    float4 position : SV_Position;
    float2 local;
    nointerpolation uint instance;
    nointerpolation uint2 id;
};
[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    float3 p = push.vertices[index].position;
    Varyings out;
    out.position = mul(push.clip_from_world, mul(push.transforms[instance], float4(p, 1.0)));
    out.local = p.xy;
    out.instance = instance;
    out.id = push.ids[instance];
    return out;
}
struct Targets {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
};
[shader("fragment")]
Targets fragment_main(Varyings input) {
    if (abs(input.local.x) < 0.25 && abs(input.local.y) < 0.25) {
        discard;
    }
    Targets out;
    out.color = push.params[input.instance].color;
    out.id = input.id;
    return out;
}
"#,
        )
        .expect("write discard shader");
        let depth_first = Settings {
            visibility_buffer: false,
            ..settings(None)
        };
        let mut renderer = Renderer::headless_on(&harness::instance(), &depth_first, SIZE, SIZE)
            .expect("a renderer");
        let mut stores = Stores::default();
        let discard_shader = stores
            .shaders
            .add("discard hole", &shader_path, Blend::Opaque)
            .expect("compile discard shader");
        let _ = fs::remove_file(&shader_path);
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.3; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.ambient_occlusion = Some(AmbientOcclusion::default());
        let front_mesh = square(&mut stores.meshes);
        let back_mesh = model_square(&mut stores.meshes);
        let green_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.1, 0.85, 0.15, 1.0),
            unlit: true,
            ..Material::default()
        });
        let back_draw =
            MeshDraw::with_material(back_mesh, green_mat, &stores.materials, &mut stores.shaders);
        let back_xform =
            Mat4::from_translation(Vec3::new(0.0, 0.0, -1.0)) * Mat4::from_scale(Vec3::splat(4.0));
        let front_xform =
            Mat4::from_translation(Vec3::new(0.0, 0.0, 0.5)) * Mat4::from_scale(Vec3::splat(2.0));
        let red = Vec4::new(0.9, 0.1, 0.1, 1.0);

        for front_first in [false, true] {
            let mut draws = Draws::default();
            if front_first {
                draws.push(front_mesh, discard_shader, front_xform, red);
                draws.push_draw(back_xform, &back_draw, 0);
            } else {
                draws.push_draw(back_xform, &back_draw, 0);
                draws.push(front_mesh, discard_shader, front_xform, red);
            }
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
            let pixels = frame_pixels(&mut renderer);
            let hole = pixel_at(&pixels, SIZE, [SIZE / 2, SIZE / 2]);
            let border = pixel_at(&pixels, SIZE, [3 * SIZE / 4, SIZE / 2]);
            assert!(
                hole[1] > 180 && hole[0] < 120,
                "front_first={front_first}: expected green through hole, got {hole:?}"
            );
            assert!(
                border[0] > 180 && border[1] < 120,
                "front_first={front_first}: expected red border, got {border:?}"
            );
        }
        shut_down(renderer);
    }
}

/// Eight interleaved unmirrored and mirrored opaque frame runs coalesce into two culled draws
/// (`CCW` and `CW`) and produce pixel-identical output to grouped draws.
pub(crate) fn interleaved_mirrored_opaque_draws_coalesce_into_two_draws() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 48;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 2.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let mut items = Vec::with_capacity(8);
    for i in 0..8usize {
        let mirrored = i % 2 == 1;
        let color = Vec4::new(
            0.15 + 0.1 * i as f32,
            0.9 - 0.1 * i as f32,
            if mirrored { 0.85 } else { 0.2 },
            1.0,
        );
        let mat = stores.materials.add(&Material {
            base_color: color,
            unlit: true,
            ..Material::default()
        });
        let draw = MeshDraw::with_material(square, mat, &stores.materials, &mut stores.shaders);
        let x = -2.8 + 0.8 * i as f32;
        let scale = Vec3::new(if mirrored { -0.6 } else { 0.6 }, 0.6, 0.6);
        let transform = Mat4::from_translation(Vec3::new(x, 0.0, 0.0)) * Mat4::from_scale(scale);
        items.push((draw, transform, x));
    }

    let mut interleaved = Draws::default();
    for (draw, transform, _) in &items {
        interleaved.push_draw(*transform, draw, 0);
    }
    let mut grouped = Draws::default();
    for i in [0, 2, 4, 6, 1, 3, 5, 7] {
        grouped.push_draw(items[i].1, &items[i].0, 0);
    }

    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &interleaved,
    );
    render_without_ui(
        &mut renderer,
        stores.data(viewport, viewpoint, &interleaved),
    );
    let drew = drawn_again(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &interleaved,
    );
    assert_eq!(
        drew,
        DrawCounts {
            draws: 2,
            instances: 8,
            triangles: 16,
        }
    );
    let interleaved_pixels = frame_pixels(&mut renderer);

    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &grouped));
    let grouped_pixels = frame_pixels(&mut renderer);
    assert_eq!(
        interleaved_pixels, grouped_pixels,
        "coalesced mirrored draws must match grouped draws pixel for pixel"
    );

    let mut seen = Vec::with_capacity(8);
    for &(_, _, x) in &items {
        let px = pixel_at(
            &interleaved_pixels,
            WIDTH,
            pixel_of(viewpoint, [WIDTH, HEIGHT], Vec3::new(x, 0.0, 0.0)),
        );
        assert!(!close(px, CLEARED), "square at x={x} was not drawn");
        assert!(!seen.contains(&px), "duplicate color {px:?} at x={x}");
        seen.push(px);
    }
    shut_down(renderer);
}
