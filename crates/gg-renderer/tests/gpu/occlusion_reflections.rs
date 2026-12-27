//! GPU tests for ambient occlusion, specular occlusion, and screen-space and ray-traced reflections.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::PI;
use std::sync::atomic::Ordering;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_gpu::harness;
use gg_renderer::{
    AlphaMode, AmbientOcclusion, Antialiasing, Atmosphere, AutoExposure, BounceLight, Channel,
    Draws, Fog, Map, Material, Materials, Mesh, MeshDraw, Meshes, Mipmaps, ModelMesh, ModelVertex,
    PackedVertex, PixelPick, Projection, Reflections, RenderData, RenderLight, RenderLightKind,
    Renderer, Sampled, Settings, SkinVertex, SkyImage, Texels, Tracing, ViewMode, Viewpoint,
    Viewport,
};

use crate::support::*;

/// The ambient occlusion tests' scene.
///
/// It holds a floor, walls, spheres ([`BALL`] the large one), a masked panel and a skinned strip.
/// The strip is posed a unit along -Z from where it was bound. A view beside a visibility buffer
/// draws the back wall, which uses a game's shader, and the strip otherwise.
struct OcclusionScene {
    draws: Draws,
    viewpoint: Viewpoint,
    ball: Vec3,
    contact: Vec3,
    corner: Vec3,
    by_back_wall: Vec3,
    open: Vec3,
    back_wall: Vec3,
    hole: Vec3,
    strip: Vec3,
    unposed: Vec3,
}

/// The ID of [`occlusion_scene`]'s large sphere.
const BALL: u64 = 7;

fn occlusion_scene(stores: &mut Stores) -> OcclusionScene {
    let plain = square(&mut stores.meshes);
    let flat = flat_shader(&mut stores.shaders);
    let model = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
    // Opaque except its middle half each way.
    let holed: Vec<[u8; 4]> = (0..16)
        .map(|i: u32| {
            let inside = |at: u32| (1..3).contains(&at);
            let alpha = if inside(i % 4) && inside(i / 4) {
                0
            } else {
                255
            };
            [255, 255, 255, alpha]
        })
        .collect();
    let holed = (stores.textures).add(
        "holed",
        [4, 4],
        holed.as_flattened(),
        Texels::Color(Mipmaps::None),
    );
    let holed = Sampled::of(holed.expect("a texture"));
    // A strip from y = -1 to 1 and x = -0.25 to 0.25, bound to joint 0.
    let mut vertices = Vec::new();
    for y in [-1.0, 1.0] {
        for x in [-0.25, 0.25] {
            vertices.push(ModelVertex {
                position: Vec3::new(x, y, 0.0),
                uv: Vec2::ZERO,
                color: Vec4::ONE,
                normal: Vec3::Z,
                tangent: Vec4::X,
            });
        }
    }
    let skin = vec![SkinVertex::new([0, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]); 4];
    let reach = [Vec3::splat(-1.5), Vec3::splat(1.5)];
    let indices = vec![0, 1, 3, 3, 2, 0];
    let strip = ModelMesh::pack_skinned("strip", &vertices, indices, Vec::new(), skin, reach);
    let strip = (stores.meshes).add_model("strip", &strip.expect("a mesh"));
    let strip = strip.expect("a mesh");
    let add = |materials: &mut Materials, material: Material| materials.add(&material);
    let gray = |color: f32, roughness: f32| Material {
        base_color: Vec4::new(color, color, color, 1.0),
        workflow: metallic(0.0, roughness),
        ..Material::default()
    };
    let floor = add(&mut stores.materials, gray(0.8, 1.0));
    let walls = add(&mut stores.materials, gray(0.7, 1.0));
    let round = add(&mut stores.materials, gray(0.8, 0.5));
    let panel = Material {
        base_color_texture: holed,
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        ..gray(0.6, 1.0)
    };
    let panel = add(&mut stores.materials, panel);
    let (materials, shaders) = (&stores.materials, &mut stores.shaders);
    let floor = MeshDraw::with_material(model, floor, materials, shaders);
    let wall = MeshDraw::with_material(model, walls, materials, shaders);
    let round = MeshDraw::with_material(ball, round, materials, shaders);
    let panel = MeshDraw::with_material(model, panel, materials, shaders);
    let standing = MeshDraw::with_material(strip, walls, materials, shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(6.0, Vec3::ZERO), &floor, 0);
    let placed = |scale: Vec3, rotation: Quat, at: Vec3| {
        Mat4::from_scale_rotation_translation(scale, rotation, at)
    };
    let left = Quat::from_rotation_y(FRAC_PI_2);
    let left = placed(Vec3::new(6.0, 4.0, 1.0), left, Vec3::new(-1.5, 2.0, 0.0));
    draws.push_draw(left, &wall, 0);
    let back = placed(
        Vec3::new(6.0, 4.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.0, 2.0, -1.0),
    );
    draws.push(plain, flat, back, Vec4::new(0.35, 0.4, 0.5, 1.0));
    let ball = Vec3::new(0.3, 0.5, 0.0);
    for (radius, at, id) in [(0.5, ball, BALL), (0.3, Vec3::new(-1.15, 0.3, 0.5), 0)] {
        draws.push_draw(placed(Vec3::splat(radius), Quat::IDENTITY, at), &round, id);
    }
    let hole = Vec3::new(-0.7, 0.3, 1.6);
    draws.push_draw(facing_up(0.8, hole), &panel, 0);
    // Bound standing at 0.8 along Z, and posed a unit along -Z from there.
    draws.push_draw(
        Mat4::from_translation(Vec3::new(2.2, 1.0, 0.8)),
        &standing,
        0,
    );
    draws.skin(strip, [Mat4::from_translation(Vec3::new(0.0, 0.0, -1.0))]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.4, 3.4),
        rotation: Quat::from_rotation_x(-0.6),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    OcclusionScene {
        draws,
        viewpoint,
        ball,
        contact: Vec3::new(0.3, 0.0, 0.4),
        corner: Vec3::new(-1.35, 0.0, -0.85),
        by_back_wall: Vec3::new(1.6, 0.0, -0.85),
        open: Vec3::new(1.8, 0.0, 1.2),
        back_wall: Vec3::new(0.5, 1.6, -1.0),
        hole,
        strip: Vec3::new(2.2, 0.0, -0.05),
        unposed: Vec3::new(2.2, 0.0, 0.95),
    }
}

/// Ambient occlusion darkens the sky's light near what hides it, in [`occlusion_scene`].
///
/// It darkens near the back wall's, the posed strip's and the panel's cut-out depths too, and
/// hardly darkens elsewhere. The back wall reads no occlusion. The frame is compared with its
/// reference, with and without TAA. Settled in a still view, each frame matches the one 8 before.
/// TAA's resolve asks that of a still pixel it keeps unclipped.
pub(crate) fn ambient_occlusion_darkens_the_skys_light_near_what_hides_it() {
    darkens_the_skys_light_near_what_hides_it(false, "ambient_occlusion");
}

/// [`ambient_occlusion_darkens_the_skys_light_near_what_hides_it`] at half the view's size,
/// upsampled by depth, against a reference of its own.
pub(crate) fn ambient_occlusion_at_half_size_darkens_the_skys_light_near_what_hides_it() {
    darkens_the_skys_light_near_what_hides_it(true, "ambient_occlusion_half");
}

fn darkens_the_skys_light_near_what_hides_it(half: bool, reference: &str) {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer_occluding(WIDTH, HEIGHT, half);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let scene = occlusion_scene(&mut stores);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    // Renders past the frame the meshes became drawable in, because that frame drew them by their
    // indices.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, draws));
    let without = frame_pixels(&mut renderer);
    let on = Some(AmbientOcclusion::default());
    let data = RenderData {
        ambient_occlusion: on,
        ..stores.data(viewport, viewpoint, draws)
    };
    render_without_ui(&mut renderer, data);
    let with = frame_pixels(&mut renderer);
    let shown = |frame: &[u8], at: Vec3| {
        let pixel = pixel_at(frame, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], at));
        i32::from(pixel[1])
    };
    for (name, at, least) in [
        ("where the floor meets the sphere", scene.contact, 12),
        ("in the corner of the walls", scene.corner, 20),
        (
            "where the floor meets the back wall",
            scene.by_back_wall,
            12,
        ),
        ("through the panel's hole", scene.hole, 12),
        ("where the floor meets the strip", scene.strip, 12),
    ] {
        let (lit, darkened) = (shown(&without, at), shown(&with, at));
        assert!(
            darkened <= lit - least,
            "{name}, {darkened} with ambient occlusion, not {least} darker than {lit} without"
        );
    }
    for (name, at) in [
        ("out in the open", scene.open),
        ("where the strip was bound", scene.unposed),
    ] {
        let (lit, darkened) = (shown(&without, at), shown(&with, at));
        assert!(
            (lit - darkened).abs() <= 6,
            "{name}, {darkened} with ambient occlusion, not near {lit} without"
        );
    }
    let wall = |frame: &[u8]| {
        let pixel = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.back_wall);
        pixel_at(frame, WIDTH, pixel)
    };
    assert_eq!(
        wall(&with),
        wall(&without),
        "the back wall reads no occlusion"
    );
    compare(reference, WIDTH, HEIGHT, &with);
    let frame = |renderer: &mut Renderer, stores: &mut Stores, antialiasing| {
        let data = RenderData {
            ambient_occlusion: on,
            antialiasing,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    };
    // Settled, the frame 8 on draws the same frame again. Noise off an 8-frame cycle, or an
    // unsettled history, wouldn't.
    for _ in 0..128 {
        frame(&mut renderer, &mut stores, Antialiasing::None);
    }
    let first = frame_pixels(&mut renderer);
    for _ in 0..8 {
        frame(&mut renderer, &mut stores, Antialiasing::None);
    }
    let again = frame_pixels(&mut renderer);
    let changed = (first.as_chunks::<4>().0.iter())
        .zip(again.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(changed, 0, "pixels differ 8 frames on in a still view");
    for _ in 0..16 {
        frame(&mut renderer, &mut stores, Antialiasing::Taa);
    }
    check(renderer, reference, WIDTH, HEIGHT);
}

/// Ambient occlusion darkens what comes into view in the second pass.
///
/// [`occlusion_scene`] is seen first looking up, so culling finds most of it outside the view. Then
/// it's seen like the other tests see it. That frame draws what came into view in the second pass,
/// depth too, and darkens where the floor meets the large sphere. A pick of the sphere in that
/// frame finds it.
pub(crate) fn ambient_occlusion_darkens_what_comes_into_view_in_the_second_pass() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    stores.ambient_occlusion = Some(AmbientOcclusion::default());
    let scene = occlusion_scene(&mut stores);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    let up = Viewpoint {
        rotation: Quat::from_rotation_x(1.2),
        ..viewpoint
    };
    settle(&mut renderer, &mut stores, viewport, up, draws);
    drawn_again(&mut renderer, &mut stores, viewport, up, draws);
    let size = [WIDTH, HEIGHT];
    let pick = PixelPick {
        tag: 1,
        pixel: pixel_of(viewpoint, size, scene.ball),
    };
    let data = RenderData {
        picks: &[pick],
        ..stores.data(viewport, viewpoint, draws)
    };
    render_without_ui(&mut renderer, data);
    let entered = frame_pixels(&mut renderer);
    // The pick is answered as the frame two after it begins.
    drawn_again(&mut renderer, &mut stores, viewport, viewpoint, draws);
    assert_eq!(renderer.picked(), [(1, BALL)], "the pick of the sphere");
    stores.ambient_occlusion = None;
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, draws));
    let lit = frame_pixels(&mut renderer);
    let shown = |frame: &[u8]| pixel_at(frame, WIDTH, pixel_of(viewpoint, size, scene.contact))[1];
    let (lit, darkened) = (i32::from(shown(&lit)), i32::from(shown(&entered)));
    assert!(
        darkened <= lit - 12,
        "where the floor meets the sphere, {darkened} as it comes into view, not 12 darker than \
         {lit} without ambient occlusion"
    );
    shut_down(renderer);
}

/// Ambient occlusion averages its noise away in a still view of [`occlusion_scene`].
///
/// The occlusion's history averages each frame's noise, with TAA or without, instead of fixing
/// grain on the screen. Settled, a frame keeps at most 0.8 of the first frame's grain. At least
/// 0.4 of the first frame's grain is only its own. On an RTX 4090, without TAA and with:
///
/// - kept 0.68 and 0.61, left 0.56 and 0.61;
/// - with a fixed noise, kept 1 and 0.69, left 0 and 0.63.
pub(crate) fn ambient_occlusion_averages_its_noise_away() {
    const WIDTH: u32 = 768;
    const HEIGHT: u32 = 512;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let scene = occlusion_scene(&mut stores);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let on = Some(AmbientOcclusion::default());
    // Returns the last of `frames` frames. The first frame resolves nothing when antialiasing
    // changes.
    let mut render = |ambient_occlusion, antialiasing, frames| {
        for _ in 0..frames {
            let data = RenderData {
                ambient_occlusion,
                antialiasing,
                ..stores.data(viewport, viewpoint, draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let lit = render(None, Antialiasing::None, 2);
    // The first frame since frames without ambient occlusion, so its history holds nothing.
    let still = render(on, Antialiasing::None, 1);
    let settled = render(on, Antialiasing::None, unless_lavapipe(64, 16));
    // Enough frames for the resolve to settle on the offsets' mean. 400 frames settle no further.
    let antialiased = render(on, Antialiasing::Taa, unless_lavapipe(128, 32));
    let [width, height] = [WIDTH as usize, HEIGHT as usize];
    let greens = |frame: &[u8]| -> Vec<f64> {
        (frame.as_chunks::<4>().0.iter())
            .map(|pixel| f64::from(pixel[1]))
            .collect()
    };
    // A summed-area table, past a row and a column of 0s.
    let summed = |values: &[f64]| {
        let row = width + 1;
        let mut sums = vec![0.0; row * (height + 1)];
        for y in 0..height {
            for x in 0..width {
                sums[(y + 1) * row + x + 1] =
                    values[y * width + x] + sums[(y + 1) * row + x] + sums[y * row + x + 1]
                        - sums[y * row + x];
            }
        }
        sums
    };
    // The mean of what `sums` sums over the pixels `reach` or less from `[x, y]` each way.
    let mean = |sums: &[f64], [x, y]: [usize; 2], reach: usize| {
        let row = width + 1;
        let [left, top, right, bottom] = [x - reach, y - reach, x + reach + 1, y + reach + 1];
        let side = (2 * reach + 1) as f64;
        (sums[bottom * row + right] - sums[bottom * row + left] - sums[top * row + right]
            + sums[top * row + left])
            / (side * side)
    };
    // Grain is the 3 by 3 mean less the 9 by 9's. The small box averages away rounding to a byte.
    // Both boxes follow the occlusion's falloff.
    const NEAR: usize = 1;
    const FAR: usize = 4;
    let lit = greens(&lit);
    let open = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.open).map(|side| side as usize);
    let floor = lit[open[1] * width + open[0]];
    let off_floor: Vec<f64> = (lit.iter())
        .map(|&green| f64::from(u8::from((green - floor).abs() > 1.0)))
        .collect();
    let off_floor = summed(&off_floor);
    let (still, settled, antialiased) = (greens(&still), greens(&settled), greens(&antialiased));
    // Darkened floor pixels whose 9 by 9, widened by 2, is all floor. The widening is there
    // because the resolve blends in what's beside an edge.
    let margin = FAR + 2;
    let darkened: Vec<[usize; 2]> = (margin..height - margin)
        .flat_map(|y| (margin..width - margin).map(move |x| [x, y]))
        .filter(|&[x, y]| {
            mean(&off_floor, [x, y], margin) == 0.0 && still[y * width + x] <= floor - 6.0
        })
        .collect();
    assert!(
        darkened.len() >= 200,
        "{} of the floor's pixels darkened, too few to measure",
        darkened.len()
    );
    let grain = |frame: &[f64]| {
        let sums = summed(frame);
        let off = |&at: &[usize; 2]| (mean(&sums, at, NEAR) - mean(&sums, at, FAR)).abs();
        darkened.iter().map(off).sum::<f64>() / darkened.len() as f64
    };
    let darkness = |frame: &[f64]| {
        let by = |&[x, y]: &[usize; 2]| lit[y * width + x] - frame[y * width + x];
        darkened.iter().map(by).sum::<f64>() / darkened.len() as f64
    };
    let (still_grain, still_darkness) = (grain(&still), darkness(&still));
    for (name, settled) in [
        ("without antialiasing", &settled),
        ("antialiased", &antialiased),
    ] {
        let kept = grain(settled);
        let apart: Vec<f64> = still.iter().zip(settled).map(|(a, b)| a - b).collect();
        let left = grain(&apart);
        assert!(
            kept <= 0.8 * still_grain,
            "{name}, settled, the floor's grain is {kept:.3}, not 0.8 of the first frame's \
             {still_grain:.3}: the noise stays from frame to frame"
        );
        assert!(
            left >= 0.4 * still_grain,
            "{name}, {left:.3} of the first frame's grain of {still_grain:.3} is its alone, not \
             0.4 of it: the settled frame shares its noise"
        );
        let darkened = darkness(settled);
        assert!(
            (darkened - still_darkness).abs() <= 0.1 * still_darkness,
            "{name}, the floor darkened by {darkened:.2} settled, not near {still_darkness:.2} in \
             the first frame"
        );
    }
    shut_down(renderer);
}

/// Ambient occlusion leaves no trail behind what moves.
///
/// [`floor_and_ball`]'s sphere rolls 1 and 3 pixels a frame, and is compared with it settled where
/// it ends. At most 400 floor pixels behind it differ by over 2 levels. That holds because each
/// frame's own range round each pixel bounds the history. On an RTX 4090:
///
/// - unbounded, 1,843 and 2,791;
/// - bounded, 265 and 289;
/// - ahead, where the occlusion comes a few frames late, 448 and 546, by at most 8 levels.
pub(crate) fn ambient_occlusion_leaves_no_trail_behind_what_moves() {
    const WIDTH: u32 = 384;
    const HEIGHT: u32 = 256;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    const FRAMES: usize = 48;
    let [width, height] = [WIDTH as usize, HEIGHT as usize];
    let unit = HEIGHT as f32 / (2.0 * FLOOR_ABOVE * math::libm::tanf(FLOOR_FOV / 2.0));
    let viewpoint = floor_seen(0, 1, SIZE);
    // Where the sphere is at `frame`, rolling `speed` pixels a frame to the view's middle at
    // `FRAMES`.
    let at = |speed: f32, frame: usize| {
        let x = (frame as f32 - FRAMES as f32) * speed / unit;
        Vec3::new(x, FLOOR_BALL, 0.0)
    };
    // The last of frames `first` to `last`, the sphere stopping where it ends up.
    let run = |speed: f32, first: usize, last: usize| {
        let mut renderer = renderer(WIDTH, HEIGHT);
        let mut stores = Stores {
            ambient_occlusion: Some(AmbientOcclusion::default()),
            ..Stores::default()
        };
        let (floor, round) = floor_and_ball(&mut stores);
        let draws = |frame: usize| floor_with_balls(&floor, &round, [at(speed, frame.min(FRAMES))]);
        let viewport = filling(SIZE);
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            &draws(first),
        );
        for frame in first..=last {
            let drawn = draws(frame);
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &drawn));
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        (pixels.as_chunks::<4>().0.iter())
            .map(|pixel| f64::from(pixel[1]))
            .collect::<Vec<f64>>()
    };
    // The sphere resting where it ends up, alike at either speed.
    let rested = run(1.0, FRAMES, FRAMES + 64);
    for speed in [1.0, 3.0] {
        let rolled = run(speed, 0, FRAMES);
        // Counts floor pixels behind the sphere, 4 or more off it, that differ by more than 2
        // levels.
        let ball = floor_balls_shown(viewpoint, SIZE, [at(speed, FRAMES)].into_iter(), 4);
        let behind = (0..height)
            .flat_map(|y| (0..width / 2).map(move |x| y * width + x))
            .filter(|&at| !ball[at] && (rolled[at] - rested[at]).abs() > 2.0)
            .count();
        assert!(
            behind <= 400,
            "rolling {speed} pixels a frame, {behind} of the floor's pixels behind the sphere \
             differ by more than 2 levels from where it rests, not at most 400: its occlusion \
             leaves a trail"
        );
    }
}

/// How high above [`occlusion_floor`] the view looks straight down at it, and its field of view.
const FLOOR_ABOVE: f32 = 3.0;

const FLOOR_FOV: f32 = PI / 3.0;

/// The radius of [`occlusion_floor`]'s spheres, and how far apart they stand.
const FLOOR_BALL: f32 = 0.25;

const FLOOR_BALLS_APART: f32 = 0.8;

/// What draws a floor of gray 0.8 and a sphere of it, sized by [`FLOOR_BALL`].
///
/// It also sets a sky of 0.5 every way in the stores.
fn floor_and_ball(stores: &mut Stores) -> (MeshDraw, MeshDraw) {
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let model = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
    let gray = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let gray = stores.materials.add(&gray);
    let (materials, shaders) = (&stores.materials, &mut stores.shaders);
    let floor = MeshDraw::with_material(model, gray, materials, shaders);
    let round = MeshDraw::with_material(ball, gray, materials, shaders);
    (floor, round)
}

/// Draws [`floor_and_ball`]'s floor, `floor`, and its sphere, `round`, standing on it centered at
/// each of `at`.
fn floor_with_balls(
    floor: &MeshDraw,
    round: &MeshDraw,
    at: impl IntoIterator<Item = Vec3>,
) -> Draws {
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), floor, 0);
    for at in at {
        let scale = Vec3::splat(FLOOR_BALL);
        let placed = Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, at);
        draws.push_draw(placed, round, 0);
    }
    draws
}

/// Where [`occlusion_floor`]'s spheres' centers are.
fn floor_balls() -> impl Iterator<Item = Vec3> + Clone {
    (-8..=8).flat_map(|x| {
        (-3..=3).map(move |z| {
            Vec3::new(x as f32, 0.0, z as f32) * FLOOR_BALLS_APART + Vec3::Y * FLOOR_BALL
        })
    })
}

/// [`floor_and_ball`]'s floor, with its spheres in rows [`FLOOR_BALLS_APART`] apart.
fn occlusion_floor(stores: &mut Stores) -> Draws {
    let (floor, round) = floor_and_ball(stores);
    floor_with_balls(&floor, &round, floor_balls())
}

/// Where frame `frame` sees [`occlusion_floor`] from.
///
/// The view looks straight down from [`FLOOR_ABOVE`]. It pans along X so the floor moves a pixel
/// left every `over` frames in a view of `size`.
fn floor_seen(frame: usize, over: usize, size: [u32; 2]) -> Viewpoint {
    let unit = size[1] as f32 / (2.0 * FLOOR_ABOVE * math::libm::tanf(FLOOR_FOV / 2.0));
    Viewpoint {
        position: Vec3::new(frame as f32 / (over as f32 * unit), FLOOR_ABOVE, 0.0).as_dvec3(),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: FLOOR_FOV,
            near: 0.1,
        },
    }
}

/// Which pixels of a view show a sphere of [`FLOOR_BALL`] at one of `centers`, or come near one.
///
/// The view is `size` pixels, from `viewpoint`, a [`floor_seen`]. Pixels go row after row. A pixel
/// comes near a sphere within `margin` pixels.
fn floor_balls_shown(
    viewpoint: Viewpoint,
    size: [u32; 2],
    centers: impl Iterator<Item = Vec3>,
    margin: usize,
) -> Vec<bool> {
    let [width, height] = size.map(|side| side as f32);
    let tan = math::libm::tanf(FLOOR_FOV / 2.0);
    let mut shows = vec![false; (size[0] * size[1]) as usize];
    for center in centers {
        let to = center - viewpoint.position.as_vec3();
        // Only pixels between the corners of the sphere's bounding box, seen on the plane a unit
        // below the eye, and one more each way, can show it. Testing every pixel took 1.4 s a
        // call in a debug build.
        let r = FLOOR_BALL;
        assert!(-to.y > r, "the spheres are below the eye");
        let depths = [-to.y - r, -to.y + r];
        let pixels = |offset: f32, scale: f32, side: f32| {
            let corners = [offset - r, offset + r].map(|at| depths.map(|depth| at / depth));
            let seen = corners.as_flattened().iter().copied();
            let low = seen.clone().fold(f32::MAX, f32::min);
            let high = seen.fold(f32::MIN, f32::max);
            let pixel = |s: f32| (s / scale + 1.0) * side / 2.0 - 0.5;
            let first = (pixel(low).floor() - 1.0).max(0.0) as u32;
            let last = (pixel(high).ceil() + 1.0).clamp(0.0, side - 1.0) as u32;
            first..last + 1
        };
        for y in pixels(to.z, tan, height) {
            for x in pixels(to.x, tan * width / height, width) {
                let ndc = Vec2::new(
                    (x as f32 + 0.5) / width * 2.0 - 1.0,
                    (y as f32 + 0.5) / height * 2.0 - 1.0,
                );
                // The view looks down -Y with its up along -Z, so its pixels' rows run down along
                // +Z.
                let way = Vec3::new(ndc.x * tan * width / height, -1.0, ndc.y * tan).normalize();
                let along = to.dot(way);
                if (to - way * along).length_squared() <= r * r {
                    shows[(y * size[0] + x) as usize] = true;
                }
            }
        }
    }
    // Widened by `margin` each way, across and then down.
    let [width, height] = size.map(|side| side as usize);
    let near =
        |line: usize, length: usize| line.saturating_sub(margin)..(line + margin + 1).min(length);
    let across: Vec<bool> = (0..width * height)
        .map(|at| near(at % width, width).any(|x| shows[at - at % width + x]))
        .collect();
    (0..width * height)
        .map(|at| near(at / width, height).any(|y| across[y * width + at % width]))
        .collect()
}

/// Ambient occlusion holds to the world as the view pans over [`occlusion_floor`].
///
/// The view pans a pixel a frame and a pixel every 8 frames, with TAA and without. Between frames
/// 8 pixels apart, at the same TAA offset, darkened floor points change by at most 0.35 of a level
/// on average.
/// On an RTX 4090, noise fixed on the screen gave 1.11 and 1.07 without TAA, and 0.50 and 0.55
/// with. The history gave 0.24 and 0.27, and 0.21 and 0.24.
pub(crate) fn ambient_occlusion_holds_to_the_world_as_the_view_pans() {
    holds_to_the_world_as_the_view_pans(false);
}

/// [`ambient_occlusion_holds_to_the_world_as_the_view_pans`] at half the view's size.
///
/// At half size, the history moves by half its pixels a frame.
pub(crate) fn ambient_occlusion_at_half_size_holds_to_the_world_as_the_view_pans() {
    holds_to_the_world_as_the_view_pans(true);
}

fn holds_to_the_world_as_the_view_pans(half: bool) {
    const WIDTH: u32 = 384;
    const HEIGHT: u32 = 256;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    // The pixels a point moves between the frames compared.
    const MOVED: usize = 8;
    // The occlusion's reach, 54 pixels here: its default radius times XeGTAO's 1.457. XeGTAO
    // repeats the view's edge pixels past the edge. So points within reach of an edge change as
    // the view pans, by 4 to 10 levels on average.
    const REACH: usize = 56;
    let [width, height] = [WIDTH as usize, HEIGHT as usize];
    let greens = |frame: &[u8]| -> Vec<f64> {
        (frame.as_chunks::<4>().0.iter())
            .map(|pixel| f64::from(pixel[1]))
            .collect()
    };
    for antialiasing in [Antialiasing::None, Antialiasing::Taa] {
        for over in [1, 8] {
            // Lavapipe draws two of the four. Without the history, all four fail. Where every frame
            // takes the same noise, only the slow pans do, most of all without TAA.
            if on_lavapipe() && (antialiasing == Antialiasing::Taa) == (over == 8) {
                continue;
            }
            let apart = MOVED * over;
            // Pairs a cycle of the offsets apart, the first once every history has settled, as it has
            // by frame 48.
            let firsts: &[usize] = if on_lavapipe() {
                &[48, 56]
            } else {
                &[96, 104, 112, 120]
            };
            let compared: Vec<usize> = (firsts.iter())
                .flat_map(|&first| [first, first + apart])
                .collect();
            let mut renderer = renderer_occluding(WIDTH, HEIGHT, half);
            let mut stores = Stores::default();
            let draws = occlusion_floor(&mut stores);
            let viewport = filling(SIZE);
            settle(
                &mut renderer,
                &mut stores,
                viewport,
                floor_seen(0, over, SIZE),
                &draws,
            );
            let mut shown = std::collections::HashMap::new();
            for frame in 0..=firsts[firsts.len() - 1] + apart {
                let data = RenderData {
                    ambient_occlusion: Some(AmbientOcclusion::default()),
                    antialiasing,
                    ..stores.data(viewport, floor_seen(frame, over, SIZE), &draws)
                };
                render_without_ui(&mut renderer, data);
                if compared.contains(&frame) {
                    shown.insert(frame, greens(&frame_pixels(&mut renderer)));
                }
            }
            // Without ambient occlusion or antialiasing, which carry nothing from frame to frame.
            let mut lit = std::collections::HashMap::new();
            for &frame in &compared {
                let data = stores.data(viewport, floor_seen(frame, over, SIZE), &draws);
                render_without_ui(&mut renderer, data);
                lit.insert(frame, greens(&frame_pixels(&mut renderer)));
            }
            shut_down(renderer);
            let (mut points, mut changed, mut lit_changed) = (0usize, 0.0, 0usize);
            for &first in firsts {
                // Points count when darkened, 6 pixels clear of the spheres' edges, and out of
                // reach of the view's edges in both frames. They must also have shown for 48
                // frames, entering from the right.
                let viewpoint = floor_seen(first, over, SIZE);
                let ball = floor_balls_shown(viewpoint, SIZE, floor_balls(), 6);
                let right = (width - REACH).min(width - 2 - 48 / over);
                let (lit_first, shown_first) = (&lit[&first], &shown[&first]);
                let (lit_then, shown_then) = (&lit[&(first + apart)], &shown[&(first + apart)]);
                for y in REACH..height - REACH {
                    for x in MOVED + REACH..right {
                        let at = y * width + x;
                        if shown_first[at] > lit_first[at] - 4.0 || ball[at] {
                            continue;
                        }
                        let then = at - MOVED;
                        points += 1;
                        changed += (shown_first[at] - shown_then[then]).abs();
                        lit_changed += usize::from(lit_first[at] != lit_then[then]);
                    }
                }
            }
            let case =
                format!("{antialiasing:?}, panning a pixel every {over} frames, half {half}");
            assert!(
                points >= 10_000,
                "{case}, {points} points darkened, too few"
            );
            assert_eq!(
                lit_changed, 0,
                "{case}, points change without ambient occlusion: the view doesn't pan by whole \
                 pixels"
            );
            let changed = changed / points as f64;
            assert!(
                changed <= 0.35,
                "{case}, the floor's darkened points change by {changed:.3} on average as the view \
                 pans 8 pixels, not at most 0.35: the occlusion's noise stays on the screen"
            );
        }
    }
}

/// Ambient occlusion darkens only the sky's light, never the lights'.
///
/// [`occlusion_scene`] under a black sky and a shadowing sun renders alike with ambient occlusion
/// and without. Its passes neither run nor take memory without a sky, under an orthographic
/// projection, or at strength 0. With a sky, under perspective, they do.
pub(crate) fn ambient_occlusion_leaves_the_lights_alone() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.0; 3]);
    let sky = SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    };
    stores.sky = Some(sky);
    stores.lights = vec![RenderLight {
        color: Vec3::splat(2.0),
        ..sun(Vec3::new(1.0, -2.0, -1.0), Some(20.0))
    }];
    let scene = occlusion_scene(&mut stores);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    // Renders past the frame that prefilters the sky, because that frame's sun's buffer is the
    // graph's.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, draws));
    let on = Some(AmbientOcclusion::default());
    // Renders a frame and returns what the graph's own images and buffers take.
    let frame = |renderer: &mut Renderer,
                 stores: &mut Stores,
                 ambient_occlusion: Option<AmbientOcclusion>,
                 sky: Option<SkyImage>,
                 viewpoint: Viewpoint| {
        let data = RenderData {
            ambient_occlusion,
            sky,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        renderer.transient_bytes()
    };
    let without = frame(&mut renderer, &mut stores, None, Some(sky), viewpoint);
    let lit = frame_pixels(&mut renderer);
    let above = looking_down(Vec3::new(0.0, 6.0, 0.0), 6.0, 10.0);
    let weak = Some(AmbientOcclusion {
        strength: 0.0,
        ..AmbientOcclusion::default()
    });
    for (name, ambient_occlusion, sky, viewpoint) in [
        ("under an orthographic projection", on, Some(sky), above),
        ("of a strength of 0", weak, Some(sky), viewpoint),
        ("without a sky", on, None, viewpoint),
    ] {
        let bytes = frame(
            &mut renderer,
            &mut stores,
            ambient_occlusion,
            sky,
            viewpoint,
        );
        assert_eq!(bytes, without, "ambient occlusion takes memory {name}");
    }
    // `"without a sky"` released the carried sky light; re-prefilter it with AO off so `with`
    // measures ambient occlusion's transient memory alone.
    let _ = frame(&mut renderer, &mut stores, None, Some(sky), viewpoint);
    let with = frame(&mut renderer, &mut stores, on, Some(sky), viewpoint);
    assert!(
        with > without,
        "ambient occlusion takes no memory, {with} bytes"
    );
    let occluded = frame_pixels(&mut renderer);
    let differ = (lit.iter().zip(&occluded)).filter(|(a, b)| a != b).count();
    assert_eq!(differ, 0, "ambient occlusion changes the lights' light");
    shut_down(renderer);
}

/// The reflection tests' scene.
///
/// Three metal floor strips, rough as `roughness` says and normal-mapped by `normals` if given, lie
/// under a red sphere, a green one and a blue panel. `mirrored` is the red sphere's middle in the
/// floor's mirror. `open` is a point whose mirror sees only sky.
pub(crate) struct ReflectionScene {
    pub(crate) draws: Draws,
    pub(crate) viewpoint: Viewpoint,
    pub(crate) mirrored: Vec3,
    pub(crate) open: Vec3,
}

pub(crate) fn reflection_scene(
    stores: &mut Stores,
    roughness: [f32; 3],
    normals: Option<Sampled>,
) -> ReflectionScene {
    let [width, height] = [128, 64];
    let sky = sky_texture(&mut stores.textures, [width, height], |_, y| {
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        if up > 0.0 {
            let pale = 1.0 - up;
            [0.25 + 0.45 * pale, 0.4 + 0.35 * pale, 0.9 - 0.05 * pale]
        } else {
            [0.12, 0.09, 0.06]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 24, 48);
    let add = |materials: &mut Materials, color: Vec4, workflow| {
        materials.add(&Material {
            base_color: color,
            workflow,
            ..Material::default()
        })
    };
    let mut draws = Draws::default();
    let turned = Quat::from_rotation_x(-FRAC_PI_2);
    for (i, roughness) in (0..).zip(roughness) {
        let floor = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
            workflow: metallic(1.0, roughness),
            normal_texture: normals,
            ..Material::default()
        });
        let floor = MeshDraw::with_material(square, floor, &stores.materials, &mut stores.shaders);
        let at = Vec3::new(-2.4 + 2.4 * i as f32, 0.0, -1.0);
        let strip = Mat4::from_scale_rotation_translation(Vec3::new(2.4, 8.0, 1.0), turned, at);
        draws.push_draw(strip, &floor, 0);
    }
    let shapes = [
        (Vec4::new(0.8, 0.1, 0.1, 1.0), Vec3::new(-2.4, 0.5, -1.0)),
        (Vec4::new(0.1, 0.7, 0.15, 1.0), Vec3::new(0.0, 0.5, -1.5)),
    ];
    for (color, at) in shapes {
        let material = add(&mut stores.materials, color, metallic(0.0, 0.4));
        let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(at), &draw, 0);
    }
    let blue = add(
        &mut stores.materials,
        Vec4::new(0.1, 0.2, 0.85, 1.0),
        metallic(0.0, 0.5),
    );
    let panel = MeshDraw::with_material(square, blue, &stores.materials, &mut stores.shaders);
    let standing = Mat4::from_scale_rotation_translation(
        Vec3::new(1.0, 1.6, 1.0),
        Quat::IDENTITY,
        Vec3::new(2.4, 0.8, -1.2),
    );
    draws.push_draw(standing, &panel, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.2, 4.0),
        rotation: Quat::from_rotation_x(-0.2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    ReflectionScene {
        draws,
        viewpoint,
        mirrored: Vec3::new(-2.4, -0.5, -1.0),
        open: Vec3::new(-1.6, 0.0, 1.5),
    }
}

/// Reflections mirror what the view shows in [`reflection_scene`], against its reference.
///
/// The first frame, with no colors kept, renders as without reflections. The next mirrors the red
/// sphere, and the sky where the mirror sees only sky. TAA and SMAA keep their blended colors, and
/// still mirror the sphere. They do so also after the camera moves past what SMAA's last frame
/// kept.
pub(crate) fn reflections_mirror_what_the_view_shows() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, draws));
    let without = frame_pixels(&mut renderer);
    let on = Some(Reflections::default());
    let reflecting = |renderer: &mut Renderer, stores: &mut Stores, antialiasing| {
        let data = RenderData {
            reflections: on,
            antialiasing,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        frame_pixels(renderer)
    };
    let first = reflecting(&mut renderer, &mut stores, Antialiasing::None);
    assert!(
        first == without,
        "a frame without colors kept to trace against renders as one without reflections"
    );
    let with = reflecting(&mut renderer, &mut stores, Antialiasing::None);
    let shown = |frame: &[u8], at: Vec3| {
        pixel_at(frame, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], at)).map(i32::from)
    };
    let [r, g, b, _] = shown(&with, scene.mirrored);
    assert!(
        r > g + 40 && r > b + 40,
        "the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let [r, _, b, _] = shown(&without, scene.mirrored);
    assert!(
        b > r,
        "without reflections, the mirror shows [{r}, _, {b}], not the sky"
    );
    let (open, sky) = (shown(&with, scene.open), shown(&without, scene.open));
    let near = open.iter().zip(sky).all(|(a, b)| (a - b).abs() <= 2);
    assert!(
        near,
        "the sky's mirror shows {open:?} with reflections, not {sky:?}"
    );
    compare("reflections", WIDTH, HEIGHT, &with);
    for _ in 0..12 {
        reflecting(&mut renderer, &mut stores, Antialiasing::Taa);
    }
    let resolved = frame_pixels(&mut renderer);
    let [r, g, b, _] = shown(&resolved, scene.mirrored);
    assert!(
        r > g + 40 && r > b + 40,
        "antialiased, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let mut blended = Vec::new();
    for _ in 0..3 {
        blended = reflecting(&mut renderer, &mut stores, Antialiasing::Smaa);
    }
    let [r, g, b, _] = shown(&blended, scene.mirrored);
    assert!(
        r > g + 40 && r > b + 40,
        "antialiased by SMAA, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    // The camera moved farther than the sphere is wide. What a ray finds comes from where that
    // point showed the frame before.
    let moved = Viewpoint {
        position: viewpoint.position + DVec3::new(0.6, 0.0, 0.0),
        ..viewpoint
    };
    let data = RenderData {
        reflections: on,
        ..stores.data(viewport, moved, draws)
    };
    render_without_ui(&mut renderer, data);
    let after = frame_pixels(&mut renderer);
    let pixel = pixel_of(moved, [WIDTH, HEIGHT], scene.mirrored);
    let [r, g, b, _] = pixel_at(&after, WIDTH, pixel).map(i32::from);
    assert!(
        r > g + 40 && r > b + 40,
        "the camera moved, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    // With the sky twice as bright and the exposure an eighth, the mirrored sphere is a quarter as
    // bright too. Reflections take the kept colors as they are, exposed.
    let sky = stores.sky.expect("the scene's sky");
    stores.sky = Some(SkyImage {
        luminance: 2.0,
        ..sky
    });
    for _ in 0..2 {
        let data = RenderData {
            reflections: on,
            exposure: 0.125,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let quartered = frame_pixels(&mut renderer);
    let mirrored = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.mirrored);
    let (was, now) = (
        pixel_at(&with, WIDTH, mirrored),
        pixel_at(&quartered, WIDTH, mirrored),
    );
    for channel in 0..3 {
        let [was, now] = [was[channel], now[channel]].map(decoded);
        assert!(
            (now - was / 4.0).abs() < 0.005,
            "a quarter of the light, the mirrored sphere's channel {channel} is {now}, not a \
             quarter of {was}"
        );
    }
    shut_down(renderer);
}

/// Reflections follow an exposure's jump in [`reflection_scene`].
///
/// The exposure adapts at once from the one the kept colors were drawn at. The third frame, about 2
/// stops darker, mirrors the sphere like the settled frames do. The kept colors are scaled by the
/// exposure's change.
pub(crate) fn reflections_follow_an_exposures_jump() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let instant = AutoExposure {
        speed_up: 1000.0,
        speed_down: 1000.0,
        ..AutoExposure::default()
    };
    let mirrored = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.mirrored);
    let mut time = 0.0;
    let mut frame = |stores: &mut Stores, auto_exposure| {
        time += 0.1;
        let data = RenderData {
            reflections: Some(Reflections::default()),
            auto_exposure,
            time,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        let pixel = pixel_at(&frame_pixels(&mut renderer), WIDTH, mirrored);
        (renderer.exposure(), pixel.map(decoded))
    };
    for _ in 0..2 {
        frame(&mut stores, None);
    }
    let shown: Vec<_> = (0..6).map(|_| frame(&mut stores, Some(instant))).collect();
    let (before, jumped, settled) = (shown[1], shown[2], shown[5]);
    assert!(
        jumped.0 < before.0 / 2.0 && (jumped.0 / settled.0 - 1.0).abs() < 0.01,
        "the exposures {:?}",
        shown.iter().map(|frame| frame.0).collect::<Vec<_>>()
    );
    let off = (jumped.1.iter().zip(settled.1)).map(|(a, b)| (a - b).abs());
    assert!(
        off.clone().all(|off| off < 0.005),
        "the mirrored sphere shows {:?} as the exposure jumps, not {:?}",
        jumped.1,
        settled.1
    );
    shut_down(renderer);
}

/// Reflections mirror what lights light under a dark sky.
///
/// [`reflection_scene`] lies under a sky of luminance 0, like an atmosphere's after sunset. Only a
/// sun lights it, exposed at a half. The mirror shows the lit red sphere, even though the sky's
/// specular light that reflections replace is none. Without reflections, it shows next to nothing.
pub(crate) fn reflections_mirror_what_lights_light_under_a_dark_sky() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let sky = stores.sky.expect("the scene's sky");
    stores.sky = Some(SkyImage {
        luminance: 0.0,
        ..sky
    });
    // From above and behind the camera, onto the spheres' fronts.
    stores.lights = vec![RenderLight {
        color: Vec3::splat(6.0),
        ..sun(Vec3::new(0.3, -1.0, -0.6), None)
    }];
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let mut frame = |reflections| {
        let data = RenderData {
            reflections,
            exposure: 0.5,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let without = frame(None);
    // The first frame keeps the colors the second traces against.
    frame(Some(Reflections::default()));
    let with = frame(Some(Reflections::default()));
    let pixel = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.mirrored);
    let [r, g, b, _] = pixel_at(&with, WIDTH, pixel).map(i32::from);
    assert!(
        r > g + 40 && r > b + 40,
        "under a dark sky, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let [r, g, b, _] = pixel_at(&without, WIDTH, pixel);
    assert!(
        r.max(g).max(b) < 24,
        "without reflections, the mirror under a dark sky shows [{r}, {g}, {b}]"
    );
    shut_down(renderer);
}

/// [`reflection_scene`] renders alike with reflections and without in three cases.
///
/// - Every surface is rougher than their `max_roughness` (strips 0.8, shapes 0.4 and 0.5, against
///   0.3). Such surfaces take only the sky's light.
/// - Under an orthographic projection, which reflections don't take.
/// - Without a sky, whose specular light they'd replace.
pub(crate) fn reflections_leave_what_they_dont_take_as_it_is() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.8; 3], None);
    let reflections = Reflections {
        max_roughness: 0.3,
        ..Reflections::default()
    };
    let draws = &scene.draws;
    let viewport = filling([WIDTH, HEIGHT]);
    let sky = stores.sky;
    settle(&mut renderer, &mut stores, viewport, scene.viewpoint, draws);
    let above = looking_down(Vec3::new(0.0, 6.0, 0.0), 8.0, 10.0);
    for (name, viewpoint, sky) in [
        (
            "on a floor rougher than their roughness",
            scene.viewpoint,
            sky,
        ),
        ("under an orthographic projection", above, sky),
        ("without a sky", scene.viewpoint, None),
    ] {
        let mut frame = |reflections| {
            let data = RenderData {
                reflections,
                sky,
                ..stores.data(viewport, viewpoint, draws)
            };
            render_without_ui(&mut renderer, data);
            frame_pixels(&mut renderer)
        };
        let without = frame(None);
        // The first frame keeps the colors the second traces against.
        frame(Some(reflections));
        let with = frame(Some(reflections));
        assert!(with == without, "reflections change the frame {name}");
    }
    shut_down(renderer);
}

/// Reflections mirror about the shading normal, not the depth's.
///
/// [`reflection_scene`]'s smooth strips are normal-mapped about 12° toward the camera. They're
/// drawn each way the view draws: by meshlets into the visibility buffer, and by indices, alone and
/// beside a ball cut into meshlets. The floor mirrors the red sphere where the mapped normal says,
/// not where a flat mirror would.
pub(crate) fn reflections_mirror_about_the_shading_normal() {
    mirror_about_the_shading_normal(false);
    if !CUT_MESHLETS.load(Ordering::Relaxed) {
        mirror_about_the_shading_normal(true);
    }
}

/// [`reflections_mirror_about_the_shading_normal`]'s check, with its models cut as [`add_model`]
/// cuts them.
///
/// With `beside_cut`, a ball cut into meshlets is added high and to the right of what it checks.
fn mirror_about_the_shading_normal(beside_cut: bool) {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A Y of 100/255 as a normal map holds it, about -0.22. It tilts toward the square's -Y.
    let pixels = [[128, 100, 255, 255]; 16];
    let texels = Texels::Map(Map::Normal);
    let added = (stores.textures).add("tilted", [4, 4], pixels.as_flattened(), texels);
    let map = Sampled::of(added.expect("a map"));
    let mut scene = reflection_scene(&mut stores, [0.05; 3], Some(map));
    if beside_cut {
        let (vertices, indices) = sphere_of(0.4, 12, 24);
        let packed = ModelMesh::pack("cut ball", &vertices, indices, Vec::new());
        let mut packed = packed.expect("a mesh");
        cut_meshlets(&mut packed);
        let ball = stores
            .meshes
            .add_model("cut ball", &packed)
            .expect("a mesh");
        let white = stores.materials.add(&Material::default());
        let ball = MeshDraw::with_material(ball, white, &stores.materials, &mut stores.shaders);
        let high = Mat4::from_translation(Vec3::new(1.2, 2.0, -3.0));
        scene.draws.push_draw(high, &ball, 0);
    }
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let mut frame = |reflections| {
        let data = RenderData {
            reflections,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let without = frame(None);
    // The first frame keeps the colors the second traces against.
    frame(Some(Reflections::default()));
    let with = frame(Some(Reflections::default()));
    // The map's normal in the world. shading.slang's `shading_normal` bends the floor's normal
    // (+Y) along its tangent (+X) and bitangent (the square's +Y, -Z).
    let mapped = Vec2::new(128.0, 100.0) / 255.0 * 2.0 - 1.0;
    let up = (1.0 - mapped.length_squared()).sqrt();
    let tilted = (Vec3::X * mapped.x - Vec3::Z * mapped.y + Vec3::Y * up).normalize();
    // The point of the first strip whose camera ray, mirrored about `normal`, passes nearest the
    // red sphere's middle.
    let middle = Vec3::new(-2.4, 0.5, -1.0);
    let mirror = |normal: Vec3| {
        let mut nearest = (f32::INFINITY, Vec3::ZERO);
        for i in 0..=240 {
            for j in 0..=400 {
                let at = Vec3::new(-3.6 + 0.01 * i as f32, 0.0, -1.0 + 0.01 * j as f32);
                let way = (at - viewpoint.position.as_vec3()).normalize();
                let ray = way - 2.0 * way.dot(normal) * normal;
                let along = (middle - at).dot(ray).max(0.0);
                let apart = (at + ray * along - middle).length();
                if apart < nearest.0 {
                    nearest = (apart, at);
                }
            }
        }
        nearest.1
    };
    let shown = |frame: &[u8], at: Vec3| {
        pixel_at(frame, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], at)).map(i32::from)
    };
    let red = |[r, g, b, _]: [i32; 4]| r > g + 40 && r > b + 40;
    let [bent, flat] = [tilted, Vec3::Y].map(mirror);
    let [seen, unseen] = [shown(&with, bent), shown(&without, bent)];
    assert!(
        red(seen) && !red(unseen),
        "where the map's normal mirrors the red sphere, the floor shows {seen:?}, and without \
         reflections {unseen:?}"
    );
    let seen = shown(&with, flat);
    assert!(
        !red(seen),
        "where a flat mirror shows the red sphere, the floor shows {seen:?}"
    );
    shut_down(renderer);
}

/// Reflections blur in place at any view size.
///
/// The test shows only the reflection: [`reflection_scene`]'s blue panel in a rough strip's mirror,
/// in views 380 and 384 pixels across. Halvings of 380 drop a column from 95, and halvings of 384
/// drop none. The narrower view shows everything 2 pixels further left, the mirror's middle too.
/// Sampled as if levels that dropped columns still spanned the view, the blur would shift the
/// narrower view's mirror right, more the farther right: 25 pixels here.
pub(crate) fn reflections_blur_in_place_at_any_view_size() {
    const HEIGHT: u32 = 256;
    // Where the panel's mirror centers across in the view's right half, weighed by how much bluer
    // than red and green it shows, and that weight.
    let center = |width: u32| {
        let mut renderer = renderer(width, HEIGHT);
        let mut stores = Stores::default();
        let viewport = filling([width, HEIGHT]);
        let scene = reflection_scene(&mut stores, [0.05, 0.05, 0.4], None);
        let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
        settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
        let reflection = Channel::Reflection;
        let shown = reflection_alone(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            draws,
            reflection,
        );
        shut_down(renderer);
        let (mut sum, mut weight) = (0.0, 0.0);
        for (i, [r, g, b]) in (0_u32..).zip(shown) {
            let x = i % width;
            if x >= width / 2 {
                let blue = (b - r.max(g)).max(0.0);
                sum += blue * (x as f32 + 0.5);
                weight += blue;
            }
        }
        (sum / weight, weight)
    };
    let (narrower, seen) = center(380);
    let (wider, _) = center(384);
    assert!(seen > 5.0, "the panel's mirror weighs {seen}");
    assert!(
        (narrower + 2.0 - wider).abs() < 1.0,
        "the panel's mirror centers at {narrower} 380 pixels across, at {wider} 384 across"
    );
}

/// The blur tests' scene, for a view 380 by 256.
///
/// - A metal floor, rough as `roughness` says.
/// - An unlit wall of `wall`, 9 units ahead.
/// - An unlit square of `color` facing the camera, `size` across and up from `at`.
///
/// The camera looks on from 1.2 up, like over [`reflection_scene`]'s.
fn backdrop_scene(
    stores: &mut Stores,
    roughness: f32,
    wall: Vec4,
    at: Vec3,
    size: Vec2,
    color: Vec4,
) -> (Draws, Viewpoint) {
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let mut draws = Draws::default();
    let mut add = |stores: &mut Stores, material: &Material, transform| {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(transform, &draw, 0);
    };
    let floor = Material {
        base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
        workflow: metallic(1.0, roughness),
        ..Material::default()
    };
    let flat = Quat::from_rotation_x(-FRAC_PI_2);
    let under = Vec3::new(0.0, 0.0, -3.0);
    let floor_at = Mat4::from_scale_rotation_translation(Vec3::new(12.0, 14.0, 1.0), flat, under);
    add(stores, &floor, floor_at);
    let unlit = |color| Material {
        base_color: color,
        unlit: true,
        ..Material::default()
    };
    let standing = |size: Vec2, at: Vec3| {
        let middle = at + Vec3::Y * size.y / 2.0;
        Mat4::from_scale_rotation_translation(size.extend(1.0), Quat::IDENTITY, middle)
    };
    let behind = Vec3::new(0.0, 0.0, -5.0);
    add(stores, &unlit(wall), standing(Vec2::new(12.0, 4.0), behind));
    add(stores, &unlit(color), standing(size, at));
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.2, 4.0),
        rotation: Quat::from_rotation_x(-0.2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    (draws, viewpoint)
}

/// Renders only the reflection of `draws` from `viewpoint`, as linear light.
///
/// A first frame keeps the view's colors, and the reflection is traced against them. `channel`
/// picks the reflection as shading takes it, or as traced.
fn reflection_alone(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
    channel: Channel,
) -> Vec<[f32; 3]> {
    for view_mode in [None, Some(ViewMode::Shading(channel))] {
        let data = RenderData {
            reflections: Some(Reflections::default()),
            view_mode,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    }
    let frame = frame_pixels(renderer);
    let pixels = frame.as_chunks::<4>().0.iter();
    pixels
        .map(|pixel| [0, 1, 2].map(|c| decoded(pixel[c])))
        .collect()
}

/// A rough reflection slides with the view.
///
/// [`backdrop_scene`]'s white bar, 0.1 wide and 1.5 up, stands before a black wall. The camera
/// steps right 2 pixels at a time over 16. In only the reflection on a rough floor, the mirror's
/// middle moves each step like a smooth floor's does.
///
/// Levels of 2 by 2 means would hold the middle at a coarse texel's middle, then jump it to the
/// next. That makes a grid the reflection steps across as the view moves. A blur as wide as each
/// pixel's own lobe, which varies, can hold the middle a pixel off a smooth floor's. It does here,
/// where it blurs about 14 pixels.
pub(crate) fn a_rough_reflection_slides_with_the_view() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let (black, white) = (Vec4::new(0.0, 0.0, 0.0, 1.0), Vec4::ONE);
    let (at, size) = (Vec3::new(0.5, 1.5, -3.5), Vec2::new(0.1, 1.5));
    let (rough, viewpoint) = backdrop_scene(&mut stores, 0.3, black, at, size, white);
    let (smooth, _) = backdrop_scene(&mut stores, 0.05, black, at, size, white);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &rough);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &smooth);
    // Where the bar's mirror centers across, weighed by its red light.
    let mut center = |draws: &Draws, viewpoint| {
        let reflection = Channel::Reflection;
        let shown = reflection_alone(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            draws,
            reflection,
        );
        let (mut sum, mut weight) = (0.0, 0.0);
        for (i, [r, _, _]) in (0_u32..).zip(shown) {
            sum += r * ((i % WIDTH) as f32 + 0.5);
            weight += r;
        }
        sum / weight
    };
    // Two pixels at the bar's mirror, about 7.8 units off. A unit a unit away is 128 / tan(30°)
    // pixels.
    let step = 2.0 * 7.8 / (128.0 / math::libm::tanf(PI / 6.0));
    let centers: Vec<_> = (0..8)
        .map(|k| {
            let moved = Viewpoint {
                position: viewpoint.position + DVec3::X * f64::from(k as f32 * step),
                ..viewpoint
            };
            (center(&rough, moved), center(&smooth, moved))
        })
        .collect();
    let (first, last) = (centers[0].1, centers[7].1);
    assert!(
        (first - last).abs() > 8.0,
        "the bar's mirror moved from {first} to {last}"
    );
    for (k, pair) in centers.windows(2).enumerate() {
        let [(rough, smooth), (rough_next, smooth_next)] = [pair[0], pair[1]];
        let [moved, moved_smooth] = [rough_next - rough, smooth_next - smooth];
        assert!(
            (moved - moved_smooth).abs() < 0.75,
            "at step {k}, the bar's mirror moves {moved} on a rough floor, {moved_smooth} on a \
             smooth one: {centers:?}"
        );
    }
    shut_down(renderer);
}

/// A rough ball's reflection holds still as the view turns.
///
/// A metal ball 0.5 rough, 86 pixels across, sits beside a white unlit ball 0.5 off. Both are over
/// [`backdrop_scene`]'s floor, too rough to reflect, and black wall. The view turns right 2 pixels
/// at a time over 64. In only the reflection, the white ball's light on the metal one neither
/// brightens and dims nor wanders over it. A steady drift, as perspective stretches the view's
/// sides, is allowed.
///
/// A flat mirror's blur, 3 times as wide on this ball, read levels whose texels span a third of
/// the ball. The blur swam as the ball moved under them.
pub(crate) fn a_rough_balls_reflection_holds_still_as_the_view_turns() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    const STEPS: usize = 32;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let black = Vec4::new(0.0, 0.0, 0.0, 1.0);
    // The backdrop's square, small and as black as the wall.
    let (at, size) = (Vec3::new(0.0, 0.0, -4.0), Vec2::splat(0.1));
    let (mut draws, viewpoint) = backdrop_scene(&mut stores, 0.7, black, at, size, black);
    // A dark sky, so only the white ball's light shows, not the floor's too.
    let sky = stores.sky.expect("the scene's sky");
    stores.sky = Some(SkyImage {
        luminance: 0.0,
        ..sky
    });
    let center = Vec3::new(0.0, 0.5, 1.5);
    let metal = Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.5),
        ..Material::default()
    };
    let white = Material {
        base_color: Vec4::ONE,
        unlit: true,
        ..Material::default()
    };
    for (radius, x, material) in [(0.5, 0.0, metal), (0.4, 1.4, white)] {
        let ball = sphere(&mut stores.meshes, radius, 24, 48);
        let material = stores.materials.add(&material);
        let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(center + Vec3::X * x), &draw, 0);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Two pixels at the view's middle. There a unit a unit away is 128 / tan(30°) pixels.
    let step = 2.0 * math::libm::tanf(PI / 6.0) / 128.0;
    let seen: Vec<_> = (0..STEPS)
        .map(|k| {
            let turned = Viewpoint {
                rotation: Quat::from_rotation_y(-step * k as f32) * viewpoint.rotation,
                ..viewpoint
            };
            let shown = reflection_alone(
                &mut renderer,
                &mut stores,
                viewport,
                turned,
                &draws,
                Channel::Reflection,
            );
            // The ball's light, and how far right of its middle that light centers.
            let (mut light, mut across) = (0.0, 0.0);
            for (i, [r, _, _]) in (0_u32..).zip(shown) {
                light += r;
                across += r * ((i % WIDTH) as f32 + 0.5);
            }
            let clip = turned.view_projection(WIDTH as f32 / HEIGHT as f32) * center.extend(1.0);
            let middle = (clip.x / clip.w + 1.0) / 2.0 * WIDTH as f32;
            (light, across / light - middle)
        })
        .collect();
    // How far the values stray, at most, from the parabola that fits them best over the steps.
    // That measures a swim's cycles, which a steady drift doesn't have.
    let stray = |values: &[f32]| {
        let middle = (STEPS - 1) as f32 / 2.0;
        let xs = || (0..STEPS).map(|k| k as f32 - middle);
        let mean_square = xs().map(|x| x * x).sum::<f32>() / STEPS as f32;
        // 1, x and x² less its mean are orthogonal over steps even about the middle, so each one
        // fits apart.
        let basis = |x: f32| [1.0, x, x * x - mean_square];
        let fit: [f32; 3] = std::array::from_fn(|i| {
            let (along, squares) = xs()
                .zip(values)
                .fold((0.0, 0.0), |(along, squares), (x, v)| {
                    let b = basis(x)[i];
                    (along + b * v, squares + b * b)
                });
            along / squares
        });
        xs().zip(values)
            .map(|(x, v)| (v - basis(x).iter().zip(fit).map(|(b, c)| b * c).sum::<f32>()).abs())
            .fold(0.0, f32::max)
    };
    let lights: Vec<_> = seen.iter().map(|(light, _)| *light).collect();
    let mean = lights.iter().sum::<f32>() / STEPS as f32;
    let pulse = stray(&lights) / mean;
    let wander = stray(&seen.iter().map(|(_, off)| *off).collect::<Vec<_>>());
    assert!(
        mean > 10.0,
        "the metal ball shows {mean} of the white ball's light"
    );
    assert!(
        pulse < 0.09 && wander < 0.6,
        "as the view turns, the ball's light strays {pulse} of its mean and its middle {wander} \
         pixels from steady: {seen:?}"
    );
    shut_down(renderer);
}

/// A rough reflection takes in only its own surface.
///
/// [`backdrop_scene`]'s rough floor mirrors the wall beside a post 0.6 wide, as blue as the wall.
/// The post's own rays turn back toward the view and find nothing. Only the reflection is shown.
/// It shows the wall's mirror as bright 3 pixels beside the post as 60 pixels further off.
/// Blurring in the post's pixels, of another surface, would dim the mirror beside the post by
/// their trust of 0.
pub(crate) fn a_rough_reflection_takes_in_its_own_surface_alone() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let (at, blue) = (Vec3::new(0.5, 0.0, -1.0), Vec4::new(0.2, 0.4, 0.9, 1.0));
    let (draws, viewpoint) = backdrop_scene(&mut stores, 0.4, blue, at, Vec2::splat(0.6), blue);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let reflection = Channel::Reflection;
    let shown = reflection_alone(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &draws,
        reflection,
    );
    // The post's left side, halfway up.
    let [x, y] = pixel_of(viewpoint, [WIDTH, HEIGHT], at + Vec3::new(-0.3, 0.3, 0.0));
    let blue = |x: u32| shown[(y * WIDTH + x) as usize][2];
    let (beside, off) = (blue(x - 3), blue(x - 63));
    assert!(
        off > 0.1 && beside > 0.9 * off,
        "the wall's mirror shows {beside} blue beside the post, {off} further off"
    );
    shut_down(renderer);
}

/// A rough reflection of a light far brighter than white spreads little wider than a white one's.
///
/// [`backdrop_scene`]'s floor, 0.4 rough, mirrors a square 0.15 across that glows 1, then 1000,
/// over a black wall under a dark sky. In only the reflection, the pixels brighter than half the
/// white square's peak are at most 4 times as many for the bright one. The blur averages light
/// reversibly tonemapped, so a texel weighs at most twice white's; about twice the area clears the
/// threshold. Averaged as light, the bright square covered 43 times the area: one hot texel lit a
/// whole level's blur, a blob that came and went as normal maps turned the rays.
pub(crate) fn a_rough_reflection_of_a_bright_light_spreads_little_wider() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let black = Vec4::new(0.0, 0.0, 0.0, 1.0);
    let shown = |glow: f32| {
        let mut renderer = renderer(WIDTH, HEIGHT);
        let mut stores = Stores::default();
        let viewport = filling([WIDTH, HEIGHT]);
        let (at, size) = (Vec3::new(0.0, 0.0, -4.0), Vec2::splat(0.1));
        let (mut draws, viewpoint) = backdrop_scene(&mut stores, 0.4, black, at, size, black);
        let sky = stores.sky.expect("the scene's sky");
        stores.sky = Some(SkyImage {
            luminance: 0.0,
            ..sky
        });
        let square = model_square(&mut stores.meshes);
        let light = stores.materials.add(&Material {
            base_color: black,
            workflow: metallic(0.0, 1.0),
            emissive: Vec3::splat(glow),
            ..Material::default()
        });
        let draw = MeshDraw::with_material(square, light, &stores.materials, &mut stores.shaders);
        let middle = Vec3::new(0.0, 0.8, -3.5);
        let placed = Mat4::from_scale_rotation_translation(
            Vec3::new(0.15, 0.15, 1.0),
            Quat::IDENTITY,
            middle,
        );
        draws.push_draw(placed, &draw, 0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let reflection = Channel::Reflection;
        let shown = reflection_alone(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            &draws,
            reflection,
        );
        shut_down(renderer);
        shown
    };
    let (white, bright) = (shown(1.0), shown(1000.0));
    let peak = white.iter().map(|[r, _, _]| *r).fold(0.0, f32::max);
    let above = |light: &[[f32; 3]]| light.iter().filter(|[r, _, _]| *r > 0.5 * peak).count();
    let (white_area, bright_area) = (above(&white), above(&bright));
    assert!(
        peak > 0.005 && white_area > 50,
        "the white square's mirror peaks at {peak} over {white_area} pixels"
    );
    assert!(
        bright_area <= 4 * white_area,
        "past half the white square's peak, its mirror covers {white_area} pixels, the bright \
         one's {bright_area}"
    );
}

/// A reflection keeps its light beside a surface too rough to show one.
///
/// [`backdrop_scene`]'s floor mirrors the wall. A patch of roughness 0.9, past the 0.6 that
/// reflections reach, lies on the floor's right, facing the same way. It traces no rays and shows
/// no reflection. The floor's mirror is as bright 3 pixels beside it as 60 pixels further off. The
/// blur there leaves the patch out, rather than taking it in as a mirror that found nothing.
pub(crate) fn a_reflection_keeps_its_light_beside_what_is_too_rough() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let blue = Vec4::new(0.2, 0.4, 0.9, 1.0);
    let post = Vec3::new(-6.0, 0.0, -1.0);
    let (mut draws, viewpoint) =
        backdrop_scene(&mut stores, 0.4, blue, post, Vec2::splat(0.1), blue);
    let rough = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
        workflow: metallic(1.0, 0.9),
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let rough = MeshDraw::with_material(square, rough, &stores.materials, &mut stores.shaders);
    let lying = Quat::from_rotation_x(-FRAC_PI_2);
    let at = Vec3::new(2.5, 0.002, 0.0);
    let patch = Mat4::from_scale_rotation_translation(Vec3::new(4.0, 2.0, 1.0), lying, at);
    draws.push_draw(patch, &rough, 0);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let shown = reflection_alone(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &draws,
        Channel::Reflection,
    );
    let [x, y] = pixel_of(viewpoint, [WIDTH, HEIGHT], Vec3::new(0.5, 0.002, -0.5));
    let blue = |x: u32| shown[(y * WIDTH + x) as usize][2];
    let (beside, off, on) = (blue(x - 3), blue(x - 63), blue(x + 6));
    assert!(
        off > 0.1 && beside > 0.95 * off,
        "the wall's mirror shows {beside} blue beside the patch, {off} further off"
    );
    assert_eq!(on, 0.0, "the patch shows a reflection");
    shut_down(renderer);
}

/// Normals images show like normals.
///
/// [`backdrop_scene`]'s floor and wall show in the normals reflections trace from, the visibility
/// buffer's or the model shaders'. They show like [`Channel::Normal`] shows a normal: up, and
/// toward the view. Shown as light, the axes of 0 would be black.
pub(crate) fn normals_images_show_as_normals() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let (at, size) = (Vec3::new(0.0, 0.0, -1.0), Vec2::splat(0.6));
    let (draws, viewpoint) = backdrop_scene(&mut stores, 0.1, gray, at, size, gray);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let name = if CUT_MESHLETS.load(Ordering::Relaxed) {
        "view normals"
    } else {
        "opaque normals"
    };
    // The first frame keeps the colors the second traces against. The tracing makes the normals.
    for view_mode in [None, Some(ViewMode::Image(name))] {
        let data = RenderData {
            reflections: Some(Reflections::default()),
            view_mode,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let shown = frame_pixels(&mut renderer);
    for (what, point, normal) in [
        ("floor", Vec3::new(-1.5, 0.0, 1.0), [128, 255, 128, 255]),
        ("wall", Vec3::new(-3.0, 3.0, -5.0), [128, 128, 255, 255]),
    ] {
        let got = pixel_at(&shown, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], point));
        assert!(
            close(got, normal),
            "{name} shows the {what} as {got:?}, not {normal:?}"
        );
    }
    shut_down(renderer);
}

/// The back depth holds closed meshes' far sides.
///
/// [`backdrop_scene`]'s floor and wall lie under two balls 0.5 in radius, the right one drawn
/// mirrored. They show in the depth of what's opaque and of its back faces, like
/// [`ViewMode::Image`] shows depth. At each ball's middle, the depths are as far as its front and
/// its back. The floor and wall hide nothing facing away, so they have no back depth.
pub(crate) fn the_back_depth_holds_closed_meshes_far_sides() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    const RADIUS: f32 = 0.5;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let (at, size) = (Vec3::new(3.0, 0.0, -4.0), Vec2::splat(0.1));
    let (mut draws, viewpoint) = backdrop_scene(&mut stores, 0.1, gray, at, size, gray);
    let ball = sphere(&mut stores.meshes, RADIUS, 24, 48);
    let white = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        unlit: true,
        ..Material::default()
    });
    let draw = MeshDraw::with_material(ball, white, &stores.materials, &mut stores.shaders);
    let centers = [Vec3::new(-0.8, 0.5, 2.5), Vec3::new(0.8, 0.5, 2.5)];
    for (center, x) in centers.into_iter().zip([1.0, -1.0]) {
        let scale = Vec3::new(x, 1.0, 1.0);
        let transform = Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, center);
        draws.push_draw(transform, &draw, 0);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The first frame keeps the colors the second traces against. The tracing frame draws the back
    // faces.
    let mut shown = |name| {
        for view_mode in [None, Some(ViewMode::Image(name))] {
            let data = RenderData {
                reflections: Some(Reflections::default()),
                view_mode,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let (front, back) = (shown("view depth"), shown("opaque back depth"));
    // A depth is the near plane's distance over the distance ahead.
    let Projection::Perspective { near, .. } = viewpoint.projection else {
        unreachable!("the backdrop's view has perspective");
    };
    let shade = |ahead: f32| 255.0 * (1.0 + math::libm::log2f(near / ahead) / 24.0);
    let eye = viewpoint.position.as_vec3();
    for center in centers {
        let at = pixel_of(viewpoint, [WIDTH, HEIGHT], center);
        let way = center - eye;
        let ahead = way.normalize().dot(viewpoint.rotation * Vec3::NEG_Z);
        let sides = [
            ("front", &front, way.length() - RADIUS),
            ("back", &back, way.length() + RADIUS),
        ];
        for (side, image, along) in sides {
            let got = f32::from(pixel_at(image, WIDTH, at)[0]);
            let expected = shade(along * ahead);
            assert!(
                (got - expected).abs() <= 2.0,
                "the ball at {center} shows its {side} as {got}, not {expected}"
            );
        }
    }
    // The floor between the balls, and the wall over them.
    for (what, point) in [
        ("floor", Vec3::new(0.0, 0.0, 1.0)),
        ("wall", Vec3::new(-3.0, 3.0, -5.0)),
    ] {
        let at = pixel_of(viewpoint, [WIDTH, HEIGHT], point);
        let (front, back) = (pixel_at(&front, WIDTH, at), pixel_at(&back, WIDTH, at));
        assert!(
            front[0] > 0 && back == [0, 0, 0, 255],
            "the {what} shows as {front:?} in front, {back:?} behind"
        );
    }
    shut_down(renderer);
}

/// The traced reflection is unblurred.
///
/// [`a_rough_reflection_slides_with_the_view`]'s white bar shows in the mirror of a floor of
/// roughness 0.4. As traced, its mirror is about as wide as the bar shows (3 pixels). As shading
/// blurs it, the mirror is several times wider. Width counts the pixels over a tenth of the
/// brightest, along the row through the mirror's middle.
pub(crate) fn the_traced_reflection_is_unblurred() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let (black, white) = (Vec4::new(0.0, 0.0, 0.0, 1.0), Vec4::ONE);
    let (at, size) = (Vec3::new(0.5, 1.5, -3.5), Vec2::new(0.1, 1.5));
    let (draws, viewpoint) = backdrop_scene(&mut stores, 0.4, black, at, size, white);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mirrored = Vec3::new(0.5, -2.25, -3.5);
    let [_, y] = pixel_of(viewpoint, [WIDTH, HEIGHT], mirrored);
    let mut wide = |channel| {
        let shown = reflection_alone(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            &draws,
            channel,
        );
        let row = &shown[(y * WIDTH) as usize..((y + 1) * WIDTH) as usize];
        let brightest = row.iter().map(|[r, _, _]| *r).fold(0.0, f32::max);
        let wide = row.iter().filter(|[r, _, _]| *r > brightest / 10.0).count();
        (wide, brightest)
    };
    let traced = wide(Channel::TracedReflection);
    let blurred = wide(Channel::Reflection);
    assert!(
        traced.1 > 0.1 && traced.0 <= 5 && blurred.0 >= 12,
        "the bar's mirror shows (pixels, brightest) {traced:?} as traced, {blurred:?} blurred"
    );
    shut_down(renderer);
}

/// The view the ball tests see: 380 by 256, [`backdrop_scene`]'s.
const BALL_VIEW: [u32; 2] = [380, 256];

/// The ball tests' red ball's color.
const BALL_RED: Vec4 = Vec4::new(0.8, 0.1, 0.1, 1.0);

/// Renders unlit balls on [`backdrop_scene`]'s floor, 0.05 rough, before its gray wall.
///
/// Each ball has a radius, a point it rests on the floor at, and a color. The balls are
/// double-sided if `double_sided`. The scene is rendered settled, then the frame keeping the colors
/// the trace reads. Returns, as 8-bit frames, the traced reflection and the rays' outcomes
/// ([`Channel::ReflectionRays`]), and the view.
fn ball_on_mirror(balls: &[(f32, Vec3, Vec4)], double_sided: bool) -> ([Vec<u8>; 2], Viewpoint) {
    let mut renderer = renderer(BALL_VIEW[0], BALL_VIEW[1]);
    let mut stores = Stores::default();
    let viewport = filling(BALL_VIEW);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    // The backdrop's square, small, off to the side.
    let (square, size) = (Vec3::new(4.0, 0.0, -4.0), Vec2::splat(0.1));
    let (mut draws, viewpoint) = backdrop_scene(&mut stores, 0.05, gray, square, size, gray);
    for &(radius, at, color) in balls {
        let ball = sphere(&mut stores.meshes, radius, 48, 96);
        let material = stores.materials.add(&Material {
            base_color: color,
            unlit: true,
            double_sided,
            ..Material::default()
        });
        let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(at + Vec3::Y * radius), &draw, 0);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let shown = [Channel::TracedReflection, Channel::ReflectionRays].map(|channel| {
        for view_mode in [None, Some(ViewMode::Shading(channel))] {
            let data = RenderData {
                reflections: Some(Reflections::default()),
                view_mode,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    });
    shut_down(renderer);
    (shown, viewpoint)
}

/// A ball's hidden side shows in the floor.
///
/// Below where [`ball_on_mirror`]'s ball, 1 in radius, touches the floor, the floor mirrors its
/// underside as a whole disc. The view doesn't show that underside.
///
/// - Down the column through its middle, 20 pixels from the first whose ray leaves its own surface
///   are trusted over 0.9 and red.
/// - Across 60 columns, the row where the red starts steps at most 2 pixels. Rays passing more than
///   the thickness behind its front were dropped, in rings and spikes stepping 6.
/// - Fewer than 1 in 1,000 of the floor's rays take their last step. 64 steps left 8.
///
/// A double-sided ball may be open. It is taken to be that thick, and drops some.
pub(crate) fn a_balls_hidden_side_shows_in_the_floor() {
    let [width, height] = BALL_VIEW;
    for double_sided in [false, true] {
        let ([traced, rays], viewpoint) =
            ball_on_mirror(&[(1.0, Vec3::ZERO, BALL_RED)], double_sided);
        let at = |image: &[u8], x, y| pixel_at(image, width, [x, y]);
        let [middle, center] = pixel_of(viewpoint, BALL_VIEW, Vec3::Y);
        // The first row below the ball in column `x`. The ball is unlit, so it shows no rays.
        let below = |x| (center..height).find(|&y| at(&rays, x, y)[..3] != [0; 3]);
        let below = |x| below(x).expect("the floor below the ball");
        let own = [255, 255, 0];
        let first = (below(middle)..height).find(|&y| at(&rays, middle, y)[..3] != own);
        let first = first.expect("rays leaving the floor below the ball");
        let column: Vec<_> = (first..first + 20)
            .map(|y| (at(&rays, middle, y), at(&traced, middle, y)))
            .collect();
        let red = |color: [u8; 4]| color[0] > color[1].saturating_add(40);
        let trusted = |&(ray, color): &([u8; 4], [u8; 4])| ray[1] > 229 && red(color);
        if double_sided {
            assert!(
                !column.iter().all(trusted),
                "the double-sided ball's underside shows (ray, color) {column:?}"
            );
            continue;
        }
        assert!(
            column.iter().all(trusted),
            "the ball's underside shows (ray, color) {column:?}"
        );
        // The row where the ball's mirror starts, in column `x`.
        let starts = |x| {
            (below(x)..height)
                .find(|&y| red(at(&traced, x, y)))
                .expect("the ball's mirror")
        };
        let rows: Vec<_> = (middle - 30..=middle + 30).map(starts).collect();
        let step = rows.windows(2).map(|pair| pair[0].abs_diff(pair[1])).max();
        assert!(step <= Some(2), "the ball's mirror starts at rows {rows:?}");
        // Rays going on past the ball step at the finest levels beside it.
        let pixels = rays.as_chunks::<4>().0;
        let traced = pixels.iter().filter(|pixel| pixel[..3] != [0; 3]).count();
        let last_step = pixels.iter().filter(|pixel| pixel[..3] == [255; 3]).count();
        assert!(
            last_step * 1000 < traced,
            "{last_step} of the floor's {traced} rays took their last step"
        );
    }
}

/// [`ball_on_mirror`]'s ball, 0.5 in radius: the floor beside its mirror, whose ray passes behind
/// it, mirrors the wall, trusted over 0.9. That ray was dropped, as far behind the ball's front.
pub(crate) fn rays_go_on_past_what_they_pass_behind() {
    let ball = (0.5, Vec3::new(0.0, 0.0, 1.0), BALL_RED);
    let ([traced, rays], viewpoint) = ball_on_mirror(&[ball], false);
    let beside = pixel_of(viewpoint, BALL_VIEW, Vec3::new(-0.45, 0.0, 0.82));
    let [ray, color] = [&rays, &traced].map(|image| pixel_at(image, BALL_VIEW[0], beside));
    assert!(
        ray[1] > 229 && ray[0] < 26 && color[0].abs_diff(color[2]) < 8 && color[1] > 100,
        "beside the ball's mirror, the ray shows {ray:?} and finds {color:?}"
    );
}

/// A ray into a ball's outline takes that ball's colors.
///
/// [`ball_on_mirror`]'s red ball, 0.5 in radius, partly hides a green one behind it. Floor rays
/// passing behind the red ball come into the green one at the red one's outline. They take the
/// green one's colors. 16 pixels mix the two, a pixel a row where their mirrors meet, like a
/// filtered edge does. Such rays used to take the outline's colors, about half red, in bands up to
/// 4 wide: 289 pixels.
pub(crate) fn a_ray_into_a_balls_outline_takes_its_colors() {
    let green = Vec4::new(0.1, 0.8, 0.1, 1.0);
    let balls = [
        (0.5, Vec3::new(0.0, 0.0, 1.0), BALL_RED),
        (0.5, Vec3::new(0.5, 0.0, -0.5), green),
    ];
    let ([traced, _], _) = ball_on_mirror(&balls, false);
    // Red and green at once, which neither ball, the gray wall nor the sky shows.
    let mixed = traced
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|[r, g, b, _]| *r > b.saturating_add(30) && *g > b.saturating_add(30))
        .count();
    assert!(mixed < 50, "{mixed} pixels mix the balls' colors");
}

/// Reflection rays tell why a ray misses.
///
/// [`backdrop_scene`]'s smooth floor's rays are colored like [`Channel::ReflectionRays`] colors
/// them.
///
/// - Green: a ray to the wall, found and trusted.
/// - Navy: a ray passing under a square standing over the floor, then behind it, past its
///   thickness. No back face bounds the square. The ray goes on. The wall where it lands is behind
///   the square, so the ray passes its reach.
/// - Blue: a ray from near the camera, over the wall, out of the view.
pub(crate) fn reflection_rays_tell_why_a_ray_misses() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let (at, size) = (Vec3::new(0.0, 1.0, -1.0), Vec2::ONE);
    let (draws, viewpoint) = backdrop_scene(&mut stores, 0.1, gray, at, size, gray);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The first frame keeps the colors the second's trace reads.
    for view_mode in [None, Some(ViewMode::Shading(Channel::ReflectionRays))] {
        let data = RenderData {
            reflections: Some(Reflections::default()),
            view_mode,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let shown = frame_pixels(&mut renderer);
    // The floor where it mirrors the wall 2 up, the point under the square, and a point near the
    // camera.
    let pixel = |at| pixel_at(&shown, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], at));
    let wall = pixel(Vec3::new(-3.0, -2.0, -5.0));
    let behind = pixel(Vec3::new(0.0, -0.6, -1.0));
    let near = pixel(Vec3::new(-1.0, 0.0, 2.3));
    assert!(
        wall[1] > 200 && wall[0] < 50 && close(behind, [0, 0, 128, 255]),
        "the wall's ray shows {wall:?}, the one behind the square {behind:?}"
    );
    assert!(close(near, [0, 0, 255, 255]), "the near ray shows {near:?}");
    shut_down(renderer);
}

/// Specular occlusion dims the sky's reflection by the way to the eye.
///
/// Squares lie under a sky of 0.5, with occlusion maps of a half. Diffuse darkens by the half.
/// Specular darkens by Lagarde and de Rousiers' specular occlusion, of the way to the eye and the
/// roughness.
///
/// - A rough dielectric darkens by a half.
/// - A smooth metal head-on darkens less, and grazing darkens more.
/// - A smooth dielectric mixes the two by its reflected share, `f`. A black one without a map
///   shows `f`.
pub(crate) fn specular_occlusion_dims_the_skys_reflection_by_the_way_to_the_eye() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 5;
    const WIDTH: u32 = SIDE * SQUARES;
    let mut renderer = renderer(WIDTH, SIDE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [2.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 0.25,
        rotation: 0.0,
    });
    let half = stores.textures.add(
        "occlusion",
        [4, 4],
        [[128, 255, 255, 255]; 16].as_flattened(),
        Texels::Map(Map::MetallicRoughness),
    );
    let half = Sampled::of(half.expect("an occlusion map"));
    let square = model_square(&mut stores.meshes);
    let occluded = |workflow| Material {
        base_color: Vec4::ONE,
        workflow,
        occlusion_texture: half,
        ..Material::default()
    };
    // Turned about X to face the view at a cosine of a quarter, so its height on screen is a
    // quarter.
    let grazing = 0.25_f32;
    let turned = Quat::from_rotation_x(math::libm::acosf(grazing));
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 0.0),
        ..Material::default()
    };
    let squares = [
        (occluded(metallic(0.0, 1.0)), Quat::IDENTITY),
        (occluded(metallic(1.0, 0.0)), Quat::IDENTITY),
        (occluded(metallic(1.0, 0.0)), turned),
        (black, Quat::IDENTITY),
        (occluded(metallic(0.0, 0.0)), Quat::IDENTITY),
    ];
    let mut draws = Draws::default();
    for (i, (material, rotation)) in (0..).zip(&squares) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let at = Vec3::new(i as f32 - (SQUARES - 1) as f32 / 2.0, 0.0, 0.0);
        draws.push_draw(Mat4::from_rotation_translation(*rotation, at), &draw, 0);
    }
    let viewport = filling([WIDTH, SIDE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    // The shader's specular occlusion, in f64. A smooth surface is as rough as the least roughness
    // shading takes.
    let occlusion = 128.0 / 255.0;
    let specular = |n_dot_v: f64, roughness: f64| {
        let alpha = roughness * roughness;
        let power = math::libm::exp2(-16.0 * alpha - 1.0);
        (math::libm::pow(n_dot_v + occlusion, power) - 1.0 + occlusion).clamp(0.0, 1.0)
    };
    let pixel = |i: u32| pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
    // What a dielectric reflects head-on, as the black square shows: Fresnel's 0.04 and multiple
    // scattering.
    let f = f64::from(decoded(pixel(3)[0])) / 0.5;
    assert!(
        (0.03..0.06).contains(&f),
        "a dielectric reflects {f} head-on"
    );
    let head_on = specular(1.0, 0.045);
    let expected = [
        occlusion,
        head_on,
        specular(f64::from(grazing), 0.045),
        f,
        (1.0 - f) * occlusion + f * head_on,
    ];
    assert!(expected[1] > occlusion + 0.15 && expected[2] < occlusion - 0.1);
    for (i, share) in (0..).zip(expected) {
        let value = encoded(0.5 * share as f32);
        let got = pixel(i);
        let near = got
            .iter()
            .zip([value, value, value, 255])
            .all(|(&a, b)| a.abs_diff(b) <= 2);
        assert!(
            near,
            "square {i} shows {got:?}, not 0.5 times {share} encoded, {value}"
        );
    }
    shut_down(renderer);
}

/// Reflections forget their kept colors at a camera cut.
///
/// A smooth metal floor mirrors a red sphere under a blue sky, then the scene cuts (`cut = true`)
/// to an identical view with a green sphere. The cut frame reflects no stale red color from before
/// the cut and renders identically to without reflections; the next frame traces fresh reflections
/// of the green sphere. A hidden view traces none either while a texture streams, and does once it's
/// there.
pub(crate) fn reflections_forget_kept_colors_at_a_cut() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, y| {
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / 32.0;
        if up > 0.0 {
            [0.25, 0.45, 0.9]
        } else {
            [0.12, 0.09, 0.06]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 24, 48);
    let floor = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
        workflow: metallic(1.0, 0.05),
        ..Material::default()
    });
    let unlit_ball = |stores: &mut Stores, color: Vec4| {
        let material = stores.materials.add(&Material {
            base_color: color,
            unlit: true,
            ..Material::default()
        });
        MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders)
    };
    let floor_draw = MeshDraw::with_material(square, floor, &stores.materials, &mut stores.shaders);
    let red_ball = unlit_ball(&mut stores, Vec4::new(0.9, 0.1, 0.1, 1.0));
    let green_ball = unlit_ball(&mut stores, Vec4::new(0.1, 0.9, 0.1, 1.0));
    let floor_at = Mat4::from_scale_rotation_translation(
        Vec3::new(4.0, 8.0, 1.0),
        Quat::from_rotation_x(-FRAC_PI_2),
        Vec3::new(0.0, 0.0, -1.0),
    );
    let ball_at = Mat4::from_translation(Vec3::new(0.0, 0.5, -1.0));
    let scene_with = |sphere_draw: &MeshDraw| {
        let mut draws = Draws::default();
        draws.push_draw(floor_at, &floor_draw, 0);
        draws.push_draw(ball_at, sphere_draw, 0);
        draws
    };
    let red_draws = scene_with(&red_ball);
    let green_draws = scene_with(&green_ball);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.2, 4.0),
        rotation: Quat::from_rotation_x(-0.2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &red_draws);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &green_draws,
    );
    let mut render = |draws: &Draws, reflections, cut| {
        let data = RenderData {
            reflections,
            cut,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let without_green = render(&green_draws, None, false);
    let on = Some(Reflections::default());
    // First frame keeps the red scene's colors; second reflects the red sphere.
    render(&red_draws, on, false);
    let with_red = render(&red_draws, on, false);
    let mirrored = pixel_of(viewpoint, [WIDTH, HEIGHT], Vec3::new(0.0, -0.5, -1.0));
    let [r, g, b, _] = pixel_at(&with_red, WIDTH, mirrored).map(i32::from);
    assert!(
        r > g + 40 && r > b + 40,
        "before the cut, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let at_cut = render(&green_draws, on, true);
    assert!(
        at_cut == without_green,
        "a cut frame must forget kept colors and render like without reflections"
    );
    let after_cut = render(&green_draws, on, false);
    let [r, g, b, _] = pixel_at(&after_cut, WIDTH, mirrored).map(i32::from);
    assert!(
        g > r + 40 && g > b + 40,
        "after the cut, the mirrored sphere shows [{r}, {g}, {b}], not green"
    );
    renderer.hide_view(true);
    renderer.set_upload_budget(SMALL_BUDGET);
    // Four frames' budget.
    (stores.textures)
        .add("large", [256, 256], vec![255; 1 << 18], Mipmaps::None)
        .expect("a texture");
    let mut hidden = (0..12).map(|_| {
        let data = RenderData {
            reflections: on,
            ..stores.data(viewport, viewpoint, &green_draws)
        };
        render_without_ui(&mut renderer, data);
        let loads = !renderer.streaming().is_empty();
        (loads, frame_pixels(&mut renderer))
    });
    let (loads, frame) = hidden.next().expect("a frame");
    assert!(
        loads && frame == without_green,
        "a hidden view traces none while a texture streams"
    );
    let (loads, frame) = hidden.last().expect("a frame");
    let [r, g, b, _] = pixel_at(&frame, WIDTH, mirrored).map(i32::from);
    assert!(
        !loads && g > r + 40 && g > b + 40,
        "once it's there, the mirrored sphere shows [{r}, {g}, {b}], not green"
    );
    shut_down(renderer);
}

/// Reflections leave out what the frame before showed in front of what they find.
///
/// A mirror floor's rays pass under a red box to a green wall, which the box hides from the camera.
/// The frame after the box goes, the rays find the wall where the kept colors still show the box: the
/// floor shows none of the box's red then, and the wall from the next frame on.
pub(crate) fn reflections_drop_the_colors_of_what_has_gone() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.001; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let cube = unit_box(&mut stores.meshes);
    let unlit = |color: Vec3| Material {
        base_color: color.extend(1.0),
        unlit: true,
        ..Material::default()
    };
    let [mirror, green, red] = [
        Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        },
        unlit(Vec3::Y),
        unlit(Vec3::X),
    ]
    .map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(cube, material, &stores.materials, &mut stores.shaders)
    });
    let mut without = Draws::default();
    let floor = boxed(Vec3::new(-4.0, -0.5, -4.0), Vec3::new(4.0, 0.0, 4.0));
    let wall = boxed(Vec3::new(-4.0, 0.0, -3.5), Vec3::new(4.0, 3.0, -3.0));
    without.push_draw(floor, &mirror, 0);
    without.push_draw(wall, &green, 0);
    let mut with = Draws::default();
    with.push_draw(floor, &mirror, 0);
    with.push_draw(wall, &green, 0);
    let at = boxed(Vec3::new(-0.3, 0.55, -1.25), Vec3::new(0.3, 1.05, -0.75));
    with.push_draw(at, &red, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.2, 3.0),
        rotation: Quat::from_rotation_x(-0.15),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE; 2]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &with);
    let [x, y] = pixel_of(viewpoint, [SIZE; 2], Vec3::new(0.0, 0.0, -1.0));
    let mut shown = |draws: &Draws| {
        let data = RenderData {
            reflections: Some(Reflections::default()),
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        light_read(&renderer)[(y * SIZE + x) as usize]
    };
    let [_, first, second] = [&with, &without, &without].map(&mut shown);
    shut_down(renderer);
    assert!(
        first.x < 0.05,
        "the floor should show none of the box that hid the wall, not {first}"
    );
    assert!(
        second.x < 0.05 && second.y > 0.8,
        "the floor should reflect the green wall the frame after, not {second}"
    );
}

/// Reflections trace in a sky-less room lit by bounce light.
///
/// With no sky and `bounce_light` enabled, a smooth metallic floor traces screen-space reflections
/// of a lit red sphere standing on it, instead of leaving reflections off without a sky.
pub(crate) fn reflections_trace_in_a_skyless_bounce_lit_room() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    let bounce_settings = Settings {
        bounce_light: true,
        ..settings(None)
    };
    let mut renderer = Renderer::headless_on(&harness::instance(), &bounce_settings, WIDTH, HEIGHT)
        .expect("a renderer");
    let mut stores = Stores {
        lights: vec![RenderLight {
            color: Vec3::splat(8.0),
            ..sun(Vec3::new(0.2, -1.0, -0.8), None)
        }],
        ..Stores::default()
    };
    assert!(stores.sky.is_none() && stores.atmosphere.is_none());
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 24, 48);
    let floor = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
        workflow: metallic(1.0, 0.05),
        ..Material::default()
    });
    let red = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.05, 0.05, 1.0),
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    });
    let floor = MeshDraw::with_material(square, floor, &stores.materials, &mut stores.shaders);
    let red = MeshDraw::with_material(ball, red, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let floor_at = Mat4::from_scale_rotation_translation(
        Vec3::new(6.0, 8.0, 1.0),
        Quat::from_rotation_x(-FRAC_PI_2),
        Vec3::new(0.0, 0.0, -1.0),
    );
    draws.push_draw(floor_at, &floor, 0);
    draws.push_draw(Mat4::from_translation(Vec3::new(0.0, 0.5, -1.0)), &red, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.2, 3.0),
        rotation: Quat::from_rotation_x(-0.25),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let bounce = Some(BounceLight::default());
    for _ in 0..2 {
        let data = RenderData {
            bounce_light: bounce,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let without = frame_pixels(&mut renderer);
    for _ in 0..3 {
        let data = RenderData {
            bounce_light: bounce,
            reflections: Some(Reflections::default()),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let with = frame_pixels(&mut renderer);
    let mirrored = pixel_of(viewpoint, [WIDTH, HEIGHT], Vec3::new(0.0, -0.5, -1.0));
    let [r, g, b, _] = pixel_at(&with, WIDTH, mirrored).map(i32::from);
    let [wr, _, _, _] = pixel_at(&without, WIDTH, mirrored).map(i32::from);
    assert!(
        r > g + 40 && r > b + 40 && r > wr + 40,
        "in a sky-less bounce-lit room, the mirror shows [{r}, {g}, {b}] with reflections against \
         red {wr} without"
    );
    shut_down(renderer);
}

/// Rough normal-mapped curved reflections stay finite, non-negative, and energy-bounded.
///
/// A rough normal-mapped metal sphere stands beside a black wall under a bright uniform sky, then
/// renders at an extreme narrow zoom FOV where un-clamped reflection spread would overflow FP16.
/// Every pixel stays finite, non-negative (guarding reflection trust `<= 1`), and within the sky's
/// radiance.
pub(crate) fn rough_normal_mapped_curved_reflections_stay_finite_and_bounded() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [32, 16], |_, _| [10.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    // High-frequency opposing normal tilts stress SSR blur curvature and neighbor weights.
    let normals: Vec<[u8; 4]> = (0u32..64)
        .map(|i| {
            let flip = (i % 8 + i / 8).is_multiple_of(2);
            if flip {
                [40, 215, 255, 255]
            } else {
                [215, 40, 255, 255]
            }
        })
        .collect();
    let map = stores
        .textures
        .add(
            "bumpy",
            [8, 8],
            normals.as_flattened(),
            Texels::Map(Map::Normal),
        )
        .expect("a normal map");
    let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
    let square = model_square(&mut stores.meshes);
    let metal = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.4),
        normal_texture: Some(Sampled::of(map)),
        ..Material::default()
    });
    let black = stores.materials.add(&Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        unlit: true,
        double_sided: true,
        ..Material::default()
    });
    let metal = MeshDraw::with_material(ball, metal, &stores.materials, &mut stores.shaders);
    let black = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(Mat4::IDENTITY, &metal, 0);
    let wall = Mat4::from_scale_rotation_translation(
        Vec3::new(2.5, 2.5, 1.0),
        Quat::from_rotation_y(0.6),
        Vec3::new(-1.6, 0.0, 0.4),
    );
    draws.push_draw(wall, &black, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.2, 3.2),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let on = Some(Reflections::default());
    for _ in 0..3 {
        let data = RenderData {
            reflections: on,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let light = light_read(&renderer);
    let check_bounded = |light: &[Vec3], label: &str| {
        for (i, pixel) in light.iter().enumerate() {
            assert!(
                pixel.is_finite(),
                "{label}: non-finite pixel at {i}: {pixel:?}"
            );
            assert!(
                pixel.min_element() >= 0.0,
                "{label}: negative pixel at {i}: {pixel:?}"
            );
            assert!(
                pixel.max_element() <= 11.5,
                "{label}: pixel exceeds sky radiance at {i}: {pixel:?}"
            );
        }
    };
    check_bounded(&light, "normal FOV");
    let center = pixel_of(viewpoint, [SIZE, SIZE], Vec3::new(0.0, 0.0, 1.0));
    let sphere_pixel = light[(center[1] * SIZE + center[0]) as usize];
    assert!(
        luminance(sphere_pixel) > 0.5,
        "sphere center should be lit by sky/reflections, got {sphere_pixel:?}"
    );
    // Extreme narrow zoom FOV where `size.y / abs(view_mul.y)` exceeds FP16 max (65504).
    let zoomed = Viewpoint {
        projection: Projection::Perspective {
            fov: math::to_radians(0.05),
            near: 0.1,
        },
        ..viewpoint
    };
    for _ in 0..2 {
        let data = RenderData {
            reflections: on,
            ..stores.data(viewport, zoomed, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    check_bounded(&light_read(&renderer), "narrow zoom FOV");
    shut_down(renderer);
}

/// A rough floor's reflection doesn't bleed from a parallel rough shelf above it.
///
/// The floor (`y = 0`) and an elevated shelf (`y = 1.2`) share the `+Y` normal and roughness 0.38.
/// A bright red panel sits above the shelf and a wide blue wall sits behind both. With the
/// plane-distance pyramid, the floor 4 pixels beside the shelf's silhouette keeps its blue
/// reflection without taking in the shelf's red blur.
pub(crate) fn rough_reflections_do_not_bleed_across_parallel_heights() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [4, 2], |_, _| [0.02, 0.06, 0.25]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let glossy = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.38),
        ..Material::default()
    });
    let red = stores.materials.add(&Material {
        base_color: Vec4::new(1.5, 0.02, 0.02, 1.0),
        unlit: true,
        ..Material::default()
    });
    let blue = stores.materials.add(&Material {
        base_color: Vec4::new(0.03, 0.12, 0.8, 1.0),
        unlit: true,
        ..Material::default()
    });
    let glossy = MeshDraw::with_material(square, glossy, &stores.materials, &mut stores.shaders);
    let red = MeshDraw::with_material(square, red, &stores.materials, &mut stores.shaders);
    let blue = MeshDraw::with_material(square, blue, &stores.materials, &mut stores.shaders);
    let horizontal = Quat::from_rotation_x(-FRAC_PI_2);
    let mut draws = Draws::default();
    draws.push_draw(
        Mat4::from_scale_rotation_translation(Vec3::new(16.0, 12.0, 1.0), horizontal, Vec3::ZERO),
        &glossy,
        0,
    );
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(1.5, 1.0, 1.0),
            horizontal,
            Vec3::new(0.0, 1.2, 1.4),
        ),
        &glossy,
        0,
    );
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(1.5, 1.8, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 2.2, -0.4),
        ),
        &red,
        0,
    );
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(18.0, 6.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 3.0, -2.5),
        ),
        &blue,
        0,
    );
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.6, 4.2),
        rotation: Quat::from_rotation_x(-0.38),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let shown = reflection_alone(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &draws,
        Channel::Reflection,
    );
    shut_down(renderer);
    let at = |[x, y]: [u32; 2]| shown[(y * WIDTH + x) as usize];
    let shelf = at(pixel_of(viewpoint, SIZE, Vec3::new(0.0, 1.2, 1.4)));
    let edge = pixel_of(viewpoint, SIZE, Vec3::new(0.75, 1.2, 1.4));
    let near = at([edge[0] + 4, edge[1]]);
    let far = at([edge[0] + 36, edge[1]]);
    assert!(
        shelf[0] > 0.35 && shelf[0] > shelf[2] + 0.25,
        "expected shelf to reflect bright red, got {shelf:?}"
    );
    assert!(
        far[2] > 0.15 && far[0] < 0.08,
        "expected open floor to reflect blue, got {far:?}"
    );
    assert!(
        near[2] > 0.15 && near[0] < far[0] + 0.05,
        "rough floor beside elevated shelf bled red reflection: near={near:?}, far={far:?}, \
         shelf={shelf:?}"
    );
}

/// Reflections and ambient occlusion track moving [`Scene`](gg_renderer::Scene) instances per pixel.
///
/// - Reflections: a bright red sphere moves across a mirror floor by more than its own diameter
///   each frame. Reprojecting hits by per-pixel world motion reflects the sphere at its current
///   mirrored position without a trailing ghost at its previous one.
/// - Ambient occlusion (without reflections, exercising the early motion-only path): a diffuse
///   panel and protruding sphere move together across the view. Per-pixel motion reprojection keeps
///   the moving crease symmetric and aligned with the static settled frame.
pub(crate) fn reflections_and_ao_follow_moving_scene_objects() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    let viewport = filling(SIZE);

    // Part 1: SSR tracks a moving Scene sphere over a smooth mirror floor.
    {
        let mut renderer = renderer(WIDTH, HEIGHT);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [4, 2], |_, _| [0.02, 0.02, 0.04]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let ball = sphere(&mut stores.meshes, 0.45, 16, 32);
        let mirror = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        });
        let red = stores.materials.add(&Material {
            base_color: Vec4::new(1.0, 0.05, 0.05, 1.0),
            unlit: true,
            ..Material::default()
        });
        let mirror =
            MeshDraw::with_material(square, mirror, &stores.materials, &mut stores.shaders);
        let red = MeshDraw::with_material(ball, red, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(12.0, 12.0, 1.0),
                Quat::from_rotation_x(-FRAC_PI_2),
                Vec3::ZERO,
            ),
            &mirror,
            0,
        );
        draws.draw_scene();
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 1.4, 3.6),
            rotation: Quat::from_rotation_x(-0.28),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        };
        let sphere_y = 0.55;
        let x_at = |frame: usize| -1.20 + 0.75 * frame as f32;
        stores.scene.set(
            0,
            Mat4::from_translation(Vec3::new(x_at(0), sphere_y, 0.0)),
            &red,
            1,
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for frame in 0..=3 {
            stores.scene.set(
                0,
                Mat4::from_translation(Vec3::new(x_at(frame), sphere_y, 0.0)),
                &red,
                1,
            );
            let data = RenderData {
                reflections: Some(Reflections::default()),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let shown = frame_pixels(&mut renderer);
        shut_down(renderer);
        // Point on the y = 0 floor mirroring `(x, sphere_y, 0)` to the camera at `(0, 1.4, 3.6)`.
        let mirror_point = |x: f32| {
            let t = 1.4 / (1.4 + sphere_y);
            Vec3::new(t * x, 0.0, 3.6 * (1.0 - t))
        };
        let current = pixel_at(
            &shown,
            WIDTH,
            pixel_of(viewpoint, SIZE, mirror_point(x_at(3))),
        );
        let previous = pixel_at(
            &shown,
            WIDTH,
            pixel_of(viewpoint, SIZE, mirror_point(x_at(2))),
        );
        assert!(
            current[0] > current[1].saturating_add(80)
                && current[0] > current[2].saturating_add(80),
            "SSR missed moving sphere at current mirrored position: current={current:?}, \
             previous={previous:?}"
        );
        assert!(
            previous[0] < previous[1].saturating_add(25),
            "SSR left a trailing ghost at previous mirrored position: previous={previous:?}, \
             current={current:?}"
        );
    }

    // Part 2: AO (without reflections) tracks a moving diffuse panel + protruding sphere.
    {
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 0.0, 3.5),
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        };
        let render_ao = |moving: bool| {
            let mut renderer = renderer(WIDTH, HEIGHT);
            let mut stores = Stores {
                ambient_occlusion: Some(AmbientOcclusion {
                    radius: 1.5,
                    strength: 1.5,
                }),
                ..Stores::default()
            };
            let sky = sky_texture(&mut stores.textures, [4, 2], |_, _| [1.0, 1.0, 1.0]);
            stores.sky = Some(SkyImage {
                texture: sky,
                luminance: 1.0,
                rotation: 0.0,
            });
            let square = model_square(&mut stores.meshes);
            let ball = sphere(&mut stores.meshes, 0.45, 16, 32);
            let matte = stores.materials.add(&Material {
                base_color: Vec4::new(0.85, 0.85, 0.85, 1.0),
                workflow: metallic(0.0, 1.0),
                ..Material::default()
            });
            let panel =
                MeshDraw::with_material(square, matte, &stores.materials, &mut stores.shaders);
            let boss = MeshDraw::with_material(ball, matte, &stores.materials, &mut stores.shaders);
            let mut draws = Draws::default();
            draws.draw_scene();
            let place = |stores: &mut Stores, x: f32| {
                stores.scene.set(
                    0,
                    Mat4::from_scale_rotation_translation(
                        Vec3::new(8.0, 4.0, 1.0),
                        Quat::IDENTITY,
                        Vec3::new(x, 0.0, 0.0),
                    ),
                    &panel,
                    1,
                );
                stores
                    .scene
                    .set(1, Mat4::from_translation(Vec3::new(x, 0.0, 0.35)), &boss, 2);
            };
            let frames = if moving { 9 } else { 12 };
            let x_at = |frame: usize| {
                if moving {
                    -0.96 + 0.12 * frame as f32
                } else {
                    0.0
                }
            };
            place(&mut stores, x_at(0));
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            for frame in 0..frames {
                place(&mut stores, x_at(frame));
                render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
            }
            let shown = frame_pixels(&mut renderer);
            shut_down(renderer);
            shown
        };
        let moved = render_ao(true);
        let settled = render_ao(false);
        let center = pixel_of(viewpoint, SIZE, Vec3::ZERO);
        let crease = pixel_at(
            &settled,
            WIDTH,
            pixel_of(viewpoint, SIZE, Vec3::new(0.50, 0.0, 0.0)),
        );
        let open = pixel_at(
            &settled,
            WIDTH,
            pixel_of(viewpoint, SIZE, Vec3::new(1.4, 0.0, 0.0)),
        );
        assert!(
            decoded(open[1]) - decoded(crease[1]) > 0.06,
            "expected AO darkening near crease: open={open:?}, crease={crease:?}"
        );
        let around =
            |frame: &[u8]| region(frame, WIDTH, [center[0] - 36, center[1] - 24], [72, 48]);
        let drift = linear_distance(&around(&moved), &around(&settled));
        assert!(
            drift < 0.03,
            "moving AO drifted {drift} in linear light from settled static reference"
        );
        let mean_luma = |frame: &[u8], x0: u32, x1: u32| {
            let mut sum = 0.0f32;
            let mut count = 0u32;
            for y in center[1] - 8..=center[1] + 8 {
                for x in x0..=x1 {
                    sum += decoded(pixel_at(frame, WIDTH, [x, y])[1]);
                    count += 1;
                }
            }
            sum / count as f32
        };
        let trail_px = pixel_of(viewpoint, SIZE, Vec3::new(-0.68, 0.0, 0.0))[0];
        let lead_px = pixel_of(viewpoint, SIZE, Vec3::new(0.68, 0.0, 0.0))[0];
        let trailing = mean_luma(&moved, trail_px - 4, trail_px + 4);
        let leading = mean_luma(&moved, lead_px - 4, lead_px + 4);
        assert!(
            (trailing - leading).abs() < 0.03,
            "moving AO left an asymmetric wake: trailing={trailing:.4}, leading={leading:.4}"
        );
    }
}

/// A unit closed box `[-0.5, 0.5]^3` with outward-facing CCW quads.
fn unit_box(meshes: &mut Meshes) -> Mesh<PackedVertex> {
    let faces = [
        (
            [
                Vec3::new(-0.5, -0.5, 0.5),
                Vec3::new(0.5, -0.5, 0.5),
                Vec3::new(0.5, 0.5, 0.5),
                Vec3::new(-0.5, 0.5, 0.5),
            ],
            Vec3::Z,
            Vec4::new(1.0, 0.0, 0.0, 1.0),
        ),
        (
            [
                Vec3::new(0.5, -0.5, -0.5),
                Vec3::new(-0.5, -0.5, -0.5),
                Vec3::new(-0.5, 0.5, -0.5),
                Vec3::new(0.5, 0.5, -0.5),
            ],
            Vec3::NEG_Z,
            Vec4::new(-1.0, 0.0, 0.0, 1.0),
        ),
        (
            [
                Vec3::new(0.5, -0.5, 0.5),
                Vec3::new(0.5, -0.5, -0.5),
                Vec3::new(0.5, 0.5, -0.5),
                Vec3::new(0.5, 0.5, 0.5),
            ],
            Vec3::X,
            Vec4::new(0.0, 0.0, -1.0, 1.0),
        ),
        (
            [
                Vec3::new(-0.5, -0.5, -0.5),
                Vec3::new(-0.5, -0.5, 0.5),
                Vec3::new(-0.5, 0.5, 0.5),
                Vec3::new(-0.5, 0.5, -0.5),
            ],
            Vec3::NEG_X,
            Vec4::new(0.0, 0.0, 1.0, 1.0),
        ),
        (
            [
                Vec3::new(-0.5, 0.5, 0.5),
                Vec3::new(0.5, 0.5, 0.5),
                Vec3::new(0.5, 0.5, -0.5),
                Vec3::new(-0.5, 0.5, -0.5),
            ],
            Vec3::Y,
            Vec4::new(1.0, 0.0, 0.0, 1.0),
        ),
        (
            [
                Vec3::new(-0.5, -0.5, -0.5),
                Vec3::new(0.5, -0.5, -0.5),
                Vec3::new(0.5, -0.5, 0.5),
                Vec3::new(-0.5, -0.5, 0.5),
            ],
            Vec3::NEG_Y,
            Vec4::new(1.0, 0.0, 0.0, 1.0),
        ),
    ];
    let uvs = [
        Vec2::new(0.0, 1.0),
        Vec2::new(1.0, 1.0),
        Vec2::new(1.0, 0.0),
        Vec2::new(0.0, 0.0),
    ];
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for (corners, normal, tangent) in faces {
        let base = vertices.len() as u32;
        for (position, uv) in corners.into_iter().zip(uvs) {
            vertices.push(ModelVertex {
                position,
                uv,
                color: Vec4::ONE,
                normal,
                tangent,
            });
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base + 2, base + 3, base]);
    }
    add_model(meshes, "unit box", &vertices, &indices)
}

/// Ray-traced reflections show geometry completely behind the camera without double-counting sky.
///
/// The camera looks straight down onto a mirror floor (`roughness = 0.05, metallic = 1.0`) with a
/// bright red wall positioned overhead (`y = 4`, behind the camera at `y = 2`) covering only the
/// left half (`x <= -0.5`). Under `ray_traced: false`, SSR rejects backward rays and shows sky on
/// both sides. Under `ray_traced: true`, the left side mirrors the red wall while sky-facing
/// pixels on the right stay identical to SSR-only. The first frame after a cut mirrors it too, and
/// so does the first at a new size, though the frame before left no colors for the screen's rays.
pub(crate) fn rt_reflections_show_geometry_behind_the_camera() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    const RESIZED: [u32; 2] = [WIDTH - 32, HEIGHT];
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.08, 0.16, 0.55]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let mirror = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.05),
        ..Material::default()
    });
    let red = stores.materials.add(&Material {
        base_color: Vec4::new(1.2, 0.04, 0.04, 1.0),
        unlit: true,
        ..Material::default()
    });
    let mirror = MeshDraw::with_material(square, mirror, &stores.materials, &mut stores.shaders);
    let red = MeshDraw::with_material(square, red, &stores.materials, &mut stores.shaders);
    let hole = stores.materials.add(&Material {
        base_color: Vec4::new(0.0, 1.0, 0.0, 0.1),
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        unlit: true,
        ..Material::default()
    });
    let glass = stores.materials.add(&Material {
        transmission: 1.0,
        workflow: metallic(0.0, 0.0),
        ..Material::default()
    });
    let hole = MeshDraw::with_material(square, hole, &stores.materials, &mut stores.shaders);
    let glass = MeshDraw::with_material(square, glass, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(12.0, Vec3::ZERO), &mirror, 0);
    // Overhead behind the camera (`y = 4.0 > camera.y = 2.0`), facing -Y, spanning x in [-6, -0.5].
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(5.5, 10.0, 1.0),
            Quat::from_rotation_x(FRAC_PI_2),
            Vec3::new(-3.25, 4.0, 0.0),
        ),
        &red,
        0,
    );
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let ssr_settings = Some(Reflections {
        ray_traced: false,
        ..Reflections::default()
    });
    for _ in 0..2 {
        let data = RenderData {
            reflections: ssr_settings,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let ssr_only = frame_pixels(&mut renderer);
    let rt_settings = Some(Reflections {
        ray_traced: true,
        ..Reflections::default()
    });
    // Several frames ensure walked BVHs finish uploading across transfer queues.
    for _ in 0..8 {
        let data = RenderData {
            reflections: rt_settings,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let rt = frame_pixels(&mut renderer);
    let data = RenderData {
        reflections: rt_settings,
        cut: true,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let cut = frame_pixels(&mut renderer);
    let data = RenderData {
        reflections: rt_settings,
        ..stores.data(filling(RESIZED), viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let resized = frame_pixels(&mut renderer);

    // Move the red wall to the right behind glass and a hole in a green mask. All three
    // instances share the floor's triangles. Only their transforms and materials differ.
    draws.clear();
    draws.push_draw(facing_up(12.0, Vec3::ZERO), &mirror, 0);
    for (y, draw) in [(4.0, &red), (3.0, &glass), (2.5, &hole)] {
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(5.5, 10.0, 1.0),
                Quat::from_rotation_x(FRAC_PI_2),
                Vec3::new(3.25, y, 0.0),
            ),
            draw,
            0,
        );
    }
    for _ in 0..3 {
        let data = RenderData {
            reflections: rt_settings,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let moved = frame_pixels(&mut renderer);
    shut_down(renderer);

    let left_px = pixel_of(viewpoint, SIZE, Vec3::new(-0.8, 0.0, 0.0));
    let right_px = pixel_of(viewpoint, SIZE, Vec3::new(0.8, 0.0, 0.0));
    let open = pixel_at(&moved, WIDTH, left_px).map(i32::from);
    let through = pixel_at(&moved, WIDTH, right_px).map(i32::from);
    assert!(
        open[2] > open[0] + 40,
        "the moved wall still blocks sky: {open:?}"
    );
    assert!(
        through[0] > through[1] + 60 && through[0] > through[2] + 60,
        "the red wall should show through the mask and glass: {through:?}"
    );
    let ssr_left = pixel_at(&ssr_only, WIDTH, left_px).map(i32::from);
    let rt_left = pixel_at(&rt, WIDTH, left_px).map(i32::from);
    let ssr_right = pixel_at(&ssr_only, WIDTH, right_px);
    let rt_right = pixel_at(&rt, WIDTH, right_px);

    assert!(
        ssr_left[2] > ssr_left[0] + 40,
        "SSR-only should fall back to blue sky on behind-camera reflection, got {ssr_left:?}"
    );
    assert!(
        rt_left[0] > rt_left[1] + 80 && rt_left[0] > rt_left[2] + 80,
        "RT reflections should mirror the bright red behind-camera wall, got {rt_left:?}"
    );
    assert_eq!(
        pixel_at(&cut, WIDTH, left_px),
        pixel_at(&rt, WIDTH, left_px),
        "the frame after a cut should mirror the wall as the one before did"
    );
    let resized_px = pixel_of(viewpoint, RESIZED, Vec3::new(-0.8, 0.0, 0.0));
    assert_eq!(
        pixel_at(&resized, WIDTH, resized_px),
        pixel_at(&rt, WIDTH, left_px),
        "the first frame at a new size should mirror the wall as the one before did"
    );
    assert!(
        ssr_right
            .iter()
            .zip(rt_right)
            .all(|(&a, b)| a.abs_diff(b) <= 2),
        "sky-facing mirror pixels changed under RT reflections (sky double-counting?): \
         ssr={ssr_right:?}, rt={rt_right:?}"
    );
}

/// Ray-traced reflections fill disoccluded wall regions hidden behind a foreground occluder.
///
/// A foreground dark occluder (`y in [0.85, 3.0], z in [-0.15, 0.15]`) hides a bright green wall
/// (`z = -2.0`) from the camera's view. A mirror floor point at `(0, 0, 1)` reflects underneath
/// the occluder directly onto the hidden wall: SSR misses it in screen space, while RT fills the
/// reflection with the hidden wall's true green color.
pub(crate) fn rt_reflections_fill_disocclusion_behind_foreground_occluder() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.04, 0.10, 0.45]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let occluder_mesh = unit_box(&mut stores.meshes);
    let mirror = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.05),
        ..Material::default()
    });
    let green = stores.materials.add(&Material {
        base_color: Vec4::new(0.05, 1.2, 0.05, 1.0),
        unlit: true,
        ..Material::default()
    });
    let dark = stores.materials.add(&Material {
        base_color: Vec4::new(0.03, 0.03, 0.03, 1.0),
        unlit: true,
        ..Material::default()
    });
    let mirror = MeshDraw::with_material(square, mirror, &stores.materials, &mut stores.shaders);
    let green = MeshDraw::with_material(square, green, &stores.materials, &mut stores.shaders);
    let dark = MeshDraw::with_material(occluder_mesh, dark, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(16.0, Vec3::ZERO), &mirror, 0);
    // Bright green wall behind the foreground occluder, facing +Z.
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(12.0, 4.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 2.0, -2.0),
        ),
        &green,
        0,
    );
    // Foreground dark occluder hiding the reflected region of the green wall from the camera.
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(2.4, 2.15, 0.3),
            Quat::IDENTITY,
            Vec3::new(0.0, 1.925, 0.0),
        ),
        &dark,
        0,
    );
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.5, 4.5),
        rotation: Quat::from_rotation_x(-0.22),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let ssr_settings = Some(Reflections {
        ray_traced: false,
        ..Reflections::default()
    });
    for _ in 0..2 {
        let data = RenderData {
            reflections: ssr_settings,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let ssr_only = frame_pixels(&mut renderer);
    let rt_settings = Some(Reflections {
        ray_traced: true,
        ..Reflections::default()
    });
    for _ in 0..8 {
        let data = RenderData {
            reflections: rt_settings,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let rt = frame_pixels(&mut renderer);
    shut_down(renderer);

    let disoccluded_px = pixel_of(viewpoint, SIZE, Vec3::new(0.0, 0.0, 1.0));
    let open_px = pixel_of(viewpoint, SIZE, Vec3::new(2.0, 0.0, 1.0));
    let ssr_dis = pixel_at(&ssr_only, WIDTH, disoccluded_px).map(i32::from);
    let rt_dis = pixel_at(&rt, WIDTH, disoccluded_px).map(i32::from);
    let rt_open = pixel_at(&rt, WIDTH, open_px).map(i32::from);

    assert!(
        ssr_dis[1] < ssr_dis[2] + 30 && ssr_dis[1] < 140,
        "SSR-only should miss the occluded green wall behind the foreground occluder, \
         got {ssr_dis:?}"
    );
    assert!(
        rt_dis[1] > rt_dis[0] + 80 && rt_dis[1] > rt_dis[2] + 80,
        "RT reflections should fill the disoccluded floor region with the green wall, \
         got {rt_dis:?}"
    );
    assert!(
        rt_open[1] > rt_open[0] + 80 && rt_open[1] > rt_open[2] + 80,
        "unobstructed floor reflection should remain bright green, got {rt_open:?}"
    );
}

/// Places a [`unit_box`] from corner `low` to corner `high`.
fn boxed(low: Vec3, high: Vec3) -> Mat4 {
    Mat4::from_scale_rotation_translation(high - low, Quat::IDENTITY, (low + high) / 2.0)
}

/// Draws a room's floor, back wall, front wall, side walls and roof, in that order.
///
/// It's 6 across and 3 high, from `z = -3` to `z = far`, inside boxes 0.5 thick that overlap at its
/// edges.
fn push_room(draws: &mut Draws, floor: &MeshDraw, wall: &MeshDraw, far: f32) {
    let (low, high) = (Vec3::new(-3.0, 0.0, -3.0), Vec3::new(3.0, 3.0, far));
    let (outer_low, outer_high) = (low - 0.5, high + 0.5);
    draws.push_draw(boxed(outer_low, outer_high.with_y(low.y)), floor, 0);
    for (from, to) in [
        (outer_low, outer_high.with_z(low.z)),
        (outer_low.with_z(high.z), outer_high),
        (outer_low, outer_high.with_x(low.x)),
        (outer_low.with_x(high.x), outer_high),
        (outer_low.with_y(high.y), outer_high),
    ] {
        draws.push_draw(boxed(from, to), wall, 0);
    }
}

/// Rays traced through the scene show what's past the reach of the screen's.
///
/// A mirror floor meets a black wall under a bright sky. The screen's rays reach 0.1, short of the
/// wall, so without the scene's the floor by it shows the sky.
pub(crate) fn rt_reflections_show_whats_past_the_screens_reach() {
    const SIZE: u32 = 128;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let cube = unit_box(&mut stores.meshes);
    let [mirror, black] = [
        Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        },
        Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            unlit: true,
            ..Material::default()
        },
    ]
    .map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(cube, material, &stores.materials, &mut stores.shaders)
    });
    let mut draws = Draws::default();
    push_room(&mut draws, &mirror, &black, 3.0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.6, 0.0),
        rotation: Quat::from_rotation_x(-0.2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE; 2]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let [x, y] = pixel_of(viewpoint, [SIZE; 2], Vec3::new(0.0, 0.0, -2.7));
    let [screen, traced] = [false, true].map(|ray_traced| {
        // Several frames, for walked hierarchies to finish uploading.
        for _ in 0..8 {
            let data = RenderData {
                reflections: Some(Reflections {
                    ray_traced,
                    distance: 0.1,
                    ..Reflections::default()
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        luminance(light_read(&renderer)[(y * SIZE + x) as usize])
    });
    shut_down(renderer);
    assert!(
        screen > 0.8 && traced < 0.02,
        "the floor should show the sky, {screen}, then the wall, {traced}"
    );
}

/// A ray's hit past the shadows' maps takes the sun by a ray of its own.
///
/// The camera faces a mirror at one end of a corridor, whose other end, 40 behind the camera, is
/// past every cascade. The sun shines on that end only once the roof is off: roofed, the mirror
/// shows it dark.
pub(crate) fn rt_reflections_shadow_what_the_shadow_maps_dont_hold() {
    const SIZE: u32 = 96;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores {
        lights: vec![RenderLight {
            color: Vec3::splat(10.0),
            ..sun(Vec3::new(0.0, -1.0, 0.8), Some(20.0))
        }],
        ..Stores::default()
    };
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.001; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let cube = unit_box(&mut stores.meshes);
    let [mirror, gray] = [
        Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        },
        Material {
            base_color: Vec4::new(0.4, 0.4, 0.4, 1.0),
            workflow: metallic(0.0, 0.95),
            ..Material::default()
        },
    ]
    .map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(cube, material, &stores.materials, &mut stores.shaders)
    });
    let mirror_at = boxed(Vec3::new(-1.0, 0.5, -2.9), Vec3::new(1.0, 2.5, -2.5));
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.5, 0.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE; 2]);
    let [x, y] = pixel_of(viewpoint, [SIZE; 2], Vec3::new(0.0, 1.5, -2.5));
    let [roofed, open] = [true, false].map(|roofed| {
        let mut room = Draws::default();
        push_room(&mut room, &gray, &gray, 40.0);
        let mut draws = Draws::default();
        if roofed {
            draws = room;
        } else {
            // The far end and the floor alone.
            let (low, high) = (Vec3::new(-3.5, -0.5, -3.5), Vec3::new(3.5, 3.5, 40.5));
            draws.push_draw(boxed(low, high.with_y(0.0)), &gray, 0);
            draws.push_draw(boxed(low.with_z(40.0), high), &gray, 0);
        }
        draws.push_draw(mirror_at, &mirror, 0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..8 {
            let data = RenderData {
                reflections: Some(Reflections {
                    ray_traced: true,
                    ..Reflections::default()
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        luminance(light_read(&renderer)[(y * SIZE + x) as usize])
    });
    shut_down(renderer);
    assert!(
        open > 0.4,
        "the sun should reach the far end in the open, which the mirror shows as {open}"
    );
    assert!(
        roofed < 0.01,
        "the roof should keep the sun off the far end, which the mirror shows as {roofed}"
    );
}

/// A reflected ray that meets many panes shows no sky through them where a roof is.
///
/// A mirror floor lies under panes that each hide a fifth of what's behind them, a green roof over
/// them and a red sky over that. Through 5 panes it shows the roof as dim as they leave it. Past the
/// most a ray passes through, it may lose the roof, but still finds no sky.
pub(crate) fn rt_reflections_through_many_panes_find_no_sky() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [20.0, 0.0, 0.0]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let cube = unit_box(&mut stores.meshes);
    let square = model_square(&mut stores.meshes);
    let [mirror, green, pane] = [
        (
            cube,
            Material {
                base_color: Vec4::ONE,
                workflow: metallic(1.0, 0.05),
                ..Material::default()
            },
        ),
        (
            cube,
            Material {
                base_color: Vec4::new(0.0, 1.0, 0.0, 1.0),
                unlit: true,
                ..Material::default()
            },
        ),
        (
            square,
            Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 0.2),
                unlit: true,
                double_sided: true,
                alpha: AlphaMode::Blend,
                ..Material::default()
            },
        ),
    ]
    .map(|(mesh, material)| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
    });
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.5, 0.0),
        rotation: Quat::from_rotation_x(-1.4),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE; 2]);
    let [x, y] = pixel_of(viewpoint, [SIZE; 2], Vec3::new(0.0, 0.0, -0.4));
    let [few, many] = [5, 12].map(|panes| {
        let mut draws = Draws::default();
        push_room(&mut draws, &mirror, &green, 3.0);
        for i in 0..panes {
            let at = Vec3::new(0.0, 1.8 + 0.08 * i as f32, 0.0);
            draws.push_draw(facing_up(5.5, at), &pane, 0);
        }
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..8 {
            let data = RenderData {
                reflections: Some(Reflections {
                    ray_traced: true,
                    ..Reflections::default()
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        light_read(&renderer)[(y * SIZE + x) as usize]
    });
    shut_down(renderer);
    // A fifth less a pane: 0.8^5.
    assert!(
        few.x < 0.01 && (few.y - 0.328).abs() < 0.02,
        "the mirror should show the roof through 5 panes, not {few}"
    );
    assert!(
        many.x < 0.01 && many.y < 0.2,
        "the mirror should show no sky through 12 panes, not {many}"
    );
}

/// Ray-traced reflections match between hardware ray queries and walked BVHs alongside bounce light.
///
/// Renders a mixed scene (mirror floor, glossy sphere, behind-camera emissive+lit wall, sun light,
/// and active `BounceLight` sharing `Before::traced`) under `Tracing::Walked` and (when supported)
/// `Tracing::Queried`, asserting pixel parity.
pub(crate) fn rt_reflections_match_between_queried_and_walked() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];

    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.2, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let render_mode = |tracing: Tracing| -> Option<Vec<u8>> {
        let settings = Settings {
            tracing,
            bounce_light: true,
            ..settings(None)
        };
        let mut renderer =
            match Renderer::headless_on(&harness::instance(), &settings, WIDTH, HEIGHT) {
                Ok(renderer) => renderer,
                Err(error) => {
                    assert_eq!(error.code(), gg_gpu::codes::GPU_NO_RAY_QUERY, "{error:#}");
                    harness::skip(format!("no ray queries: {error}"));
                    return None;
                }
            };
        renderer.read_light(true);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.06, 0.14, 0.40]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            color: Vec3::splat(3.0),
            ..sun(Vec3::new(0.4, -0.8, -0.4), Some(12.0))
        }];
        let square = model_square(&mut stores.meshes);
        let ball = sphere(&mut stores.meshes, 0.45, 16, 32);
        let mirror = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        });
        let glossy = stores.materials.add(&Material {
            base_color: Vec4::new(0.85, 0.85, 0.85, 1.0),
            workflow: metallic(0.2, 0.15),
            ..Material::default()
        });
        let red_wall = stores.materials.add(&Material {
            base_color: Vec4::new(0.95, 0.10, 0.08, 1.0),
            workflow: metallic(0.0, 0.9),
            emissive: Vec3::new(0.8, 0.05, 0.04),
            ..Material::default()
        });
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let mirror = MeshDraw::with_material(square, mirror, materials, shaders);
        let glossy = MeshDraw::with_material(ball, glossy, materials, shaders);
        let red_wall = MeshDraw::with_material(square, red_wall, materials, shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(10.0, Vec3::ZERO), &mirror, 0);
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.75, 0.55, 0.0)),
            &glossy,
            0,
        );
        // Overhead behind the camera (`y = 4.5 > 2.2`), facing -Y, spanning x in [-5.0, -0.3].
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(4.7, 10.0, 1.0),
                Quat::from_rotation_x(FRAC_PI_2),
                Vec3::new(-2.65, 4.5, 0.0),
            ),
            &red_wall,
            0,
        );
        let viewport = filling(SIZE);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let rt_reflections = Some(Reflections {
            ray_traced: true,
            ..Reflections::default()
        });
        let bounce = Some(BounceLight { spacing: 0.75 });
        for frame in 1..=unless_lavapipe(120, 16) {
            let data = RenderData {
                reflections: rt_reflections,
                bounce_light: bounce,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            if frame >= 8 && !renderer.bounce_light_settling() {
                break;
            }
        }
        let hdr = light_read(&renderer);
        for (i, pixel) in hdr.iter().enumerate() {
            assert!(
                pixel.is_finite() && pixel.min_element() >= 0.0,
                "{tracing:?}: non-finite or negative pixel {i}: {pixel:?}"
            );
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        Some(pixels)
    };

    let walked = render_mode(Tracing::Walked).expect("any GPU walks hierarchies");
    let mirror_px = pixel_of(viewpoint, SIZE, Vec3::new(-0.75, 0.0, 0.0));
    let walked_mirror = pixel_at(&walked, WIDTH, mirror_px).map(i32::from);
    assert!(
        walked_mirror[0] > walked_mirror[1] + 40 && walked_mirror[0] > walked_mirror[2] + 40,
        "walked RT reflections should reflect the red behind-camera wall, got {walked_mirror:?}"
    );
    let Some(queried) = render_mode(Tracing::Queried) else {
        return;
    };
    let queried_mirror = pixel_at(&queried, WIDTH, mirror_px).map(i32::from);
    let dist = linear_distance(&walked, &queried);
    assert!(
        dist < 0.03,
        "walked and queried RT reflections diverged: linear_dist={dist:.4}, \
         walked_mirror={walked_mirror:?}, queried_mirror={queried_mirror:?}"
    );
    assert!(
        walked_mirror
            .iter()
            .zip(queried_mirror)
            .all(|(&a, b)| (a - b).abs() <= 12),
        "behind-camera mirror pixel diverged between walked ({walked_mirror:?}) and queried \
         ({queried_mirror:?})"
    );
}

/// Ray-traced reflections leave a matte scene lit as before under synchronization validation.
///
/// Every surface is rougher than the cutoff, leaving no misses for the ray-traced fallback.
pub(crate) fn rt_reflections_leave_matte_surfaces_unchanged() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.2, 0.3, 0.5]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 16, 32);
    let matte = stores.materials.add(&Material {
        base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let floor = MeshDraw::with_material(square, matte, &stores.materials, &mut stores.shaders);
    let sphere_draw = MeshDraw::with_material(ball, matte, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(10.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(10.0, 4.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 2.0, -2.5),
        ),
        &floor,
        0,
    );
    draws.push_draw(
        Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0)),
        &sphere_draw,
        0,
    );
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.6, 3.6),
        rotation: Quat::from_rotation_x(-0.35),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let without = light_read(&renderer);
    let rt_settings = Some(Reflections {
        ray_traced: true,
        max_roughness: 0.6,
        ..Reflections::default()
    });
    // The first frame keeps the colors the next three trace against.
    for _ in 0..4 {
        let data = RenderData {
            reflections: rt_settings,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let hdr = light_read(&renderer);
    assert_eq!(hdr.len(), (WIDTH * HEIGHT) as usize);
    assert_eq!(without.len(), hdr.len());
    let mut sum_luma = 0.0f32;
    for (i, pixel) in hdr.iter().enumerate() {
        assert!(
            pixel.is_finite() && pixel.min_element() >= 0.0,
            "non-finite or negative pixel {i}: {pixel:?}"
        );
        assert!(
            (*pixel - without[i]).abs().max_element() < 1.0e-3,
            "matte pixel {i} changed from {:?} to {pixel:?}",
            without[i]
        );
        sum_luma += luminance(*pixel);
    }
    let mean_luma = sum_luma / hdr.len() as f32;
    assert!(
        mean_luma > 0.05,
        "expected lit matte scene output, got mean_luma={mean_luma:.4}"
    );
    shut_down(renderer);
}

/// Mirror floor pixels near a resting sphere show no AO contact halo when RT verifies open sky.
///
/// A dark sphere rests on a mirror (`roughness = 0.05`) floor under a uniform bright sky with
/// GTAO enabled. Just beside the sphere's base, floor pixels whose mirror ray misses the sphere
/// and escapes to the sky match the unoccluded reference under `ray_traced: true` (both with and
/// without `BounceLight`), while `ray_traced: false` and a rough (`roughness = 0.5`) floor retain
/// contact occlusion.
pub fn rt_reflections_mirror_floor_has_no_ao_contact_halo() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];

    let eye = Vec3::new(0.0, 1.4, 2.8);
    let forward = (Vec3::new(0.0, 0.25, 0.0) - eye).normalize();
    let right = forward.cross(Vec3::Y).normalize();
    let up = right.cross(forward);
    let viewpoint = Viewpoint {
        position: eye.as_dvec3(),
        rotation: Quat::from_mat3(&math::Mat3::from_cols(right, up, -forward)),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling(SIZE);
    // Floor point 0.153 m from the sphere surface: well inside GTAO radius, while its reflected
    // ray clears the sphere by > 0.12 m and escapes straight to the sky.
    let probe_px = pixel_of(viewpoint, SIZE, Vec3::new(0.42, 0.0, 0.0));

    let make_scene = |roughness: f32| -> (Stores, Draws) {
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [0.6; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let ball = sphere(&mut stores.meshes, 0.5, 24, 48);
        let floor_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, roughness),
            ..Material::default()
        });
        let sphere_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.2, 0.2, 0.2, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        });
        let floor =
            MeshDraw::with_material(square, floor_mat, &stores.materials, &mut stores.shaders);
        let ball =
            MeshDraw::with_material(ball, sphere_mat, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(16.0, Vec3::ZERO), &floor, 0);
        draws.push_draw(Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0)), &ball, 0);
        (stores, draws)
    };

    let sample_probe = |renderer: &Renderer| -> f32 {
        let hdr = light_read(renderer);
        let px = hdr[(probe_px[1] * WIDTH + probe_px[0]) as usize];
        assert!(
            px.is_finite() && px.min_element() >= 0.0,
            "invalid HDR pixel at {probe_px:?}: {px:?}"
        );
        luminance(px)
    };

    let ao = AmbientOcclusion {
        radius: 0.8,
        strength: 1.2,
    };
    let rt_on = Some(Reflections {
        ray_traced: true,
        ..Reflections::default()
    });
    let ssr_only = Some(Reflections {
        ray_traced: false,
        ..Reflections::default()
    });

    // Mirror floor (roughness = 0.05), both without and with DDGI bounce light.
    {
        let tracing = if WALKED.load(Ordering::Relaxed) {
            Tracing::Walked
        } else {
            Tracing::Queried
        };
        let settings = Settings {
            tracing,
            bounce_light: true,
            ..settings(None)
        };
        let mut renderer =
            match Renderer::headless_on(&harness::instance(), &settings, WIDTH, HEIGHT) {
                Ok(renderer) => renderer,
                Err(error) => {
                    assert_eq!(error.code(), gg_gpu::codes::GPU_NO_RAY_QUERY, "{error:#}");
                    harness::skip(format!("no ray queries: {error}"));
                    return;
                }
            };
        renderer.read_light(true);
        let (mut stores, draws) = make_scene(0.05);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let render_mode = |renderer: &mut Renderer,
                           stores: &mut Stores,
                           ao_opt: Option<AmbientOcclusion>,
                           refl_opt: Option<Reflections>,
                           bounce_opt: Option<BounceLight>,
                           frames: u32,
                           cut_first: bool|
         -> f32 {
            for i in 0..frames {
                let data = RenderData {
                    ambient_occlusion: ao_opt,
                    reflections: refl_opt,
                    bounce_light: bounce_opt,
                    cut: cut_first && i == 0,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(renderer, data);
            }
            sample_probe(renderer)
        };

        let ref_no_ao = render_mode(&mut renderer, &mut stores, None, rt_on, None, 4, true);
        let rt_with_ao = render_mode(&mut renderer, &mut stores, Some(ao), rt_on, None, 6, true);
        let ssr_with_ao = render_mode(
            &mut renderer,
            &mut stores,
            Some(ao),
            ssr_only,
            None,
            6,
            true,
        );

        assert!(
            ref_no_ao > 0.3,
            "expected bright sky reflection on mirror floor, got {ref_no_ao:.4}"
        );
        assert!(
            rt_with_ao >= ref_no_ao * 0.94,
            "RT mirror floor kept an AO contact halo without bounce light: rt_with_ao={rt_with_ao:.4}, \
             ref_no_ao={ref_no_ao:.4}"
        );
        assert!(
            ssr_with_ao < ref_no_ao * 0.88,
            "SSR-only mirror floor should retain contact AO without verified sky: \
             ssr_with_ao={ssr_with_ao:.4}, ref_no_ao={ref_no_ao:.4}"
        );

        // Settle DDGI bounce light probes, then check AO + RT + DDGI has no contact halo.
        let bounce = Some(BounceLight { spacing: 1.5 });
        for frame in 1..=64 {
            let data = RenderData {
                ambient_occlusion: None,
                reflections: rt_on,
                bounce_light: bounce,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            if frame >= 8 && !renderer.bounce_light_settling() {
                break;
            }
        }
        let ref_ddgi_no_ao = sample_probe(&renderer);
        let rt_ddgi_with_ao = render_mode(
            &mut renderer,
            &mut stores,
            Some(ao),
            rt_on,
            bounce,
            6,
            false,
        );
        assert!(
            rt_ddgi_with_ao >= ref_no_ao * 0.90
                && (rt_ddgi_with_ao - ref_ddgi_no_ao).abs() <= ref_no_ao * 0.08,
            "RT mirror floor kept a contact halo under DDGI + GTAO: \
             rt_ddgi_with_ao={rt_ddgi_with_ao:.4}, ref_ddgi_no_ao={ref_ddgi_no_ao:.4}, \
             ref_no_ao={ref_no_ao:.4}"
        );
        shut_down(renderer);
    }

    // Rough floor (roughness = 0.50) retains contact occlusion even with `ray_traced: true`.
    {
        let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
            return;
        };
        renderer.read_light(true);
        let (mut stores, draws) = make_scene(0.50);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let mut render_mode = |ao_opt: Option<AmbientOcclusion>, frames: u32| -> f32 {
            for i in 0..frames {
                let data = RenderData {
                    ambient_occlusion: ao_opt,
                    reflections: rt_on,
                    cut: i == 0,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            sample_probe(&renderer)
        };

        let rough_no_ao = render_mode(None, 4);
        let rough_with_ao = render_mode(Some(ao), 6);
        assert!(
            rough_with_ao < rough_no_ao * 0.90,
            "rough floor should retain contact AO under RT reflections: \
             rough_with_ao={rough_with_ao:.4}, rough_no_ao={rough_no_ao:.4}"
        );
        shut_down(renderer);
    }
}

/// Reflections in dense height fog and atmospheric aerial haze are single-fogged and match RT.
///
/// Part 1 renders a glossy metallic floor in dense uniform height fog reflecting a bright emissive
/// wall, with a narrow foreground occluder blocking direct view at `x = 0` so SSR handles the open
/// region while RT handles the occluded region. Asserts SSR (both analytic and volumetric fog) is
/// single-fogged (not double-fogged) and matches RT. Part 2 repeats the SSR-vs-RT check over a
/// 12 km distant wall under a hazy `Atmosphere`, and that volumetric fog too thin to see leaves both.
pub fn reflections_in_fog_are_not_double_fogged_and_match_rt() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];

    // Part 1: Dense uniform height fog (analytic + volumetric) — SSR vs RT vs single-fogged theory.
    {
        let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
            return;
        };
        renderer.read_light(true);

        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.02; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let floor_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        });
        let column_mat = stores.materials.add(&Material {
            base_color: Vec4::ZERO,
            workflow: metallic(0.0, 1.0),
            emissive: Vec3::splat(4.0),
            ..Material::default()
        });
        let occ_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.05, 0.05, 0.05, 1.0),
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        });
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, floor_mat, materials, shaders);
        let column = MeshDraw::with_material(square, column_mat, materials, shaders);
        let occ = MeshDraw::with_material(square, occ_mat, materials, shaders);

        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        // Bright emissive wall at z = -6.
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(12.0, 6.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(0.0, 3.0, -6.0),
            ),
            &column,
            0,
        );
        // Small foreground occluder at z = 1 covering y in [1.3, 3.8]: hides the wall along
        // x = 0 up past its top (which projects to y = 3.67 at z = 1) so SSR misses at (0, 0, 0),
        // while eye -> (0, 0, 0) passes at y = 0.33 and (0, 0, 0) -> (0, 2, -6) never reaches z = 1.
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(1.2, 2.5, 1.0),
                Quat::IDENTITY,
                Vec3::new(0.0, 2.55, 1.0),
            ),
            &occ,
            0,
        );

        let eye = Vec3::new(0.0, 2.0, 6.0);
        let forward = (Vec3::new(0.0, 0.8, -6.0) - eye).normalize();
        let right = forward.cross(Vec3::Y).normalize();
        let up = right.cross(forward);
        let viewpoint = Viewpoint {
            position: eye.as_dvec3(),
            rotation: Quat::from_mat3(&math::Mat3::from_cols(right, up, -forward)),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        };
        let viewport = filling(SIZE);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let p_open = Vec3::new(2.0, 0.0, 0.0);
        let p_occ = Vec3::new(0.0, 0.0, 0.0);
        let px_open = pixel_of(viewpoint, SIZE, p_open);
        let px_occ = pixel_of(viewpoint, SIZE, p_occ);

        let density = 0.12_f32;
        let analytic_fog = Fog {
            density,
            falloff: 0.0,
            height: 0.0,
            start: 0.0,
            opacity: 1.0,
            color: Vec3::ONE,
            luminance: 1.0,
            sun: 0.0,
            anisotropy: 0.0,
            volume: 0.0,
        };
        let volumed_fog = Fog {
            volume: 64.0,
            ..analytic_fog
        };
        let ssr_cfg = Some(Reflections {
            ray_traced: false,
            ..Reflections::default()
        });
        let rt_cfg = Some(Reflections {
            ray_traced: true,
            ..Reflections::default()
        });

        let mut render_and_sample =
            |fog: Fog, refl: Option<Reflections>, frames: u32| -> (f32, f32) {
                for i in 0..frames {
                    let data = RenderData {
                        fog: Some(fog),
                        reflections: refl,
                        cut: i == 0,
                        ..stores.data(viewport, viewpoint, &draws)
                    };
                    render_without_ui(&mut renderer, data);
                }
                let hdr = light_read(&renderer);
                let l_open = luminance(light_mean(&hdr, WIDTH, px_open, 1));
                let l_occ = luminance(light_mean(&hdr, WIDTH, px_occ, 1));
                (l_open, l_occ)
            };

        let (ssr_analytic_open, ssr_analytic_occ) = render_and_sample(analytic_fog, ssr_cfg, 4);
        let (ssr_volumed_open, _) = render_and_sample(volumed_fog, ssr_cfg, 4);
        let (_, rt_occ) = render_and_sample(analytic_fog, rt_cfg, 6);

        // Analytic single-fogged vs double-fogged reflection radiance at p_open and p_occ
        // (including the 0.02 ambient fog in-scattering over the total path).
        let d_eye_open = (p_open - eye).length();
        let h_open = Vec3::new(4.0, 2.0, -6.0);
        let d_refl_open = (h_open - p_open).length();
        let d_direct_open = (h_open - eye).length();
        let t_single_open = math::libm::expf(-density * (d_eye_open + d_refl_open));
        let expected_single_open = 4.0 * t_single_open + 0.02 * (1.0 - t_single_open);
        let t_double_open = math::libm::expf(-density * (d_eye_open + d_direct_open));
        let double_fogged_open = 4.0 * t_double_open + 0.02 * (1.0 - t_double_open);

        let d_eye_occ = (p_occ - eye).length();
        let h_occ = Vec3::new(0.0, 2.0, -6.0);
        let d_refl_occ = (h_occ - p_occ).length();
        let t_single_occ = math::libm::expf(-density * (d_eye_occ + d_refl_occ));
        let expected_single_occ = 4.0 * t_single_occ + 0.02 * (1.0 - t_single_occ);

        assert!(
            ssr_analytic_occ < 0.15,
            "expected SSR-only to miss behind the foreground occluder, got {ssr_analytic_occ:.4}"
        );
        assert!(
            ssr_analytic_open > double_fogged_open * 1.5
                && (ssr_analytic_open - expected_single_open).abs() < 0.15,
            "SSR reflection in height fog was double-fogged or mismatched: \
             got={ssr_analytic_open:.4}, single={expected_single_open:.4}, \
             double={double_fogged_open:.4}"
        );
        assert!(
            (ssr_volumed_open - ssr_analytic_open).abs() < 0.10,
            "SSR reflection under volumetric fog diverged from analytic fog: \
             volumed={ssr_volumed_open:.4}, analytic={ssr_analytic_open:.4}"
        );
        assert!(
            (rt_occ - expected_single_occ).abs() < 0.15,
            "RT reflection in height fog mismatched single-fogged expectation: \
             rt={rt_occ:.4}, single={expected_single_occ:.4}"
        );
        // Normalized by each ray's exact single-fog transmittance, SSR and RT agree closely.
        let ssr_norm = ssr_analytic_open / expected_single_open;
        let rt_norm = rt_occ / expected_single_occ;
        assert!(
            (ssr_norm - rt_norm).abs() < 0.12,
            "SSR and RT reflections disagreed in fog: ssr_norm={ssr_norm:.4}, rt_norm={rt_norm:.4}"
        );
        shut_down(renderer);
    }

    // Part 2: Distant hazy Atmosphere — SSR un-haze/re-haze matches RT single-haze.
    {
        let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
            return;
        };
        renderer.read_light(true);

        let mut stores = Stores {
            atmosphere: Some(Atmosphere {
                mie: 40.0,
                ..Atmosphere::EARTH
            }),
            lights: vec![RenderLight {
                color: Vec3::splat(100_000.0),
                ..sun(Vec3::new(0.0, -0.5, -0.866), None)
            }],
            ..Stores::default()
        };
        let square = model_square(&mut stores.meshes);
        let floor_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        });
        let wall_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        });
        let occ_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.05, 0.05, 0.05, 1.0),
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        });
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, floor_mat, materials, shaders);
        let wall = MeshDraw::with_material(square, wall_mat, materials, shaders);
        let occ = MeshDraw::with_material(square, occ_mat, materials, shaders);

        let mut draws = Draws::default();
        draws.push_draw(facing_up(12_000.0, Vec3::ZERO), &floor, 0);
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(12_000.0, 3_000.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(0.0, 1_500.0, -6_000.0),
            ),
            &wall,
            0,
        );
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(1_200.0, 1_300.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(0.0, 1_000.0, 1_000.0),
            ),
            &occ,
            0,
        );

        let eye = Vec3::new(0.0, 500.0, 6_000.0);
        let forward = (Vec3::new(0.0, 250.0, -6_000.0) - eye).normalize();
        let right = forward.cross(Vec3::Y).normalize();
        let up = right.cross(forward);
        let viewpoint = Viewpoint {
            position: eye.as_dvec3(),
            rotation: Quat::from_mat3(&math::Mat3::from_cols(right, up, -forward)),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 10.0,
            },
        };
        let viewport = filling(SIZE);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let px_open = pixel_of(viewpoint, SIZE, Vec3::new(2_000.0, 0.0, 0.0));
        let px_occ = pixel_of(viewpoint, SIZE, Vec3::new(0.0, 0.0, 0.0));
        let far_rt = Some(Reflections {
            distance: 20_000.0,
            thickness: 50.0,
            max_roughness: 0.6,
            ray_traced: true,
        });
        let mut lit = |reflections, fog: Option<Fog>| {
            for _ in 0..6 {
                let data = RenderData {
                    exposure: 1.0e-5,
                    reflections,
                    fog,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            light_read(&renderer)
        };
        // Fog too thin to see, whose volume lights the air that the screen's rays cross, changes
        // nothing.
        let far_ssr = far_rt.map(|rt| Reflections {
            ray_traced: false,
            ..rt
        });
        let thin = Fog {
            density: 1.0e-9,
            falloff: 0.0,
            ..Fog::default()
        };
        let [clear, thin] = [None, Some(thin)]
            .map(|fog| luminance(light_mean(&lit(far_ssr, fog), WIDTH, px_open, 1)));
        assert!(
            (clear - thin).abs() < 0.05 * clear,
            "a reflection shows {thin:.4} in fog too thin to see, not {clear:.4}"
        );
        let hdr = lit(far_rt, None);
        let ssr_open = light_mean(&hdr, WIDTH, px_open, 1);
        let rt_occ = light_mean(&hdr, WIDTH, px_occ, 1);
        assert!(
            ssr_open.is_finite()
                && rt_occ.is_finite()
                && luminance(ssr_open) > 0.05
                && luminance(rt_occ) > 0.05,
            "expected bright finite atmospheric reflections: ssr_open={ssr_open:?}, rt_occ={rt_occ:?}"
        );
        let rel_diff =
            (luminance(ssr_open) - luminance(rt_occ)).abs() / luminance(rt_occ).max(1.0e-4);
        assert!(
            rel_diff < 0.25,
            "SSR and RT diverged under hazy Atmosphere: ssr_open={ssr_open:?}, \
             rt_occ={rt_occ:?}, rel_diff={rel_diff:.4}"
        );
        shut_down(renderer);
    }
}

/// Ray-traced reflections select mip levels analytically via ray cones and regularize secondary-hit
/// roughness against sub-pixel GGX fireflies.
///
/// - Part 1: A mirror floor looks up at two off-frustum overhead panels carrying distinct colors
///   per mip level (`Texels::ColorLevels`). The `[256, 256]` panel samples mip >= 2 (blue) under
///   the propagated ray cone, while the `[16, 16]` panel stays at mip 0 (red).
/// - Part 2: Under an upward directional light aligned with the mirror reflection peak, a flat
///   `0.045` metal ceiling is floored at `RT_MIN_HIT_ROUGHNESS = 0.12`, and a curved `0.25 m`
///   sphere widens further via `filtered_roughness` from analytical vertex-normal derivatives.
pub(crate) fn rt_reflections_use_ray_cone_mip_lod_and_regularize_hit_roughness() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];

    let facing_down = |side: f32, at: Vec3| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(side, side, 1.0),
            Quat::from_rotation_x(FRAC_PI_2),
            at,
        )
    };
    let looking_down_perspective = Viewpoint {
        position: DVec3::new(0.0, 1.5, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling(SIZE);
    let rt_cfg = Some(Reflections {
        ray_traced: true,
        ..Reflections::default()
    });

    // Part 1: Ray-cone mip LOD selection on off-frustum reflected textures.
    {
        let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
            return;
        };
        renderer.read_light(true);

        let mut stores = Stores::default();
        // Give the scene a faint sky so the mirror floor shades as a lit reflector rather than
        // falling into the engine's unlit-scene flat base-color preview mode.
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.005, 0.005, 0.005]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let mip_chain = |side: u32, color_at: fn(usize) -> [u8; 4]| -> Vec<u8> {
            let mut bytes = Vec::new();
            for (level, [w, h]) in gg_gpu::mip_sizes(side, side).enumerate() {
                let c = color_at(level);
                for _ in 0..(w as usize * h as usize) {
                    bytes.extend_from_slice(&c);
                }
            }
            bytes
        };
        let high_res = stores
            .textures
            .add(
                "rt mip 256",
                [256, 256],
                mip_chain(256, |level| match level {
                    0 => [255, 0, 0, 255],
                    1 => [0, 255, 0, 255],
                    _ => [0, 0, 255, 255],
                }),
                Texels::ColorLevels,
            )
            .expect("256x256 mip-colored texture");
        let low_res = stores
            .textures
            .add(
                "rt mip 16",
                [16, 16],
                mip_chain(16, |level| match level {
                    0 => [255, 0, 0, 255],
                    _ => [0, 0, 255, 255],
                }),
                Texels::ColorLevels,
            )
            .expect("16x16 mip-colored texture");

        let square = model_square(&mut stores.meshes);
        let floor_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        });
        let left_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            base_color_texture: Sampled::of(high_res),
            unlit: true,
            ..Material::default()
        });
        let right_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            base_color_texture: Sampled::of(low_res),
            unlit: true,
            ..Material::default()
        });
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, floor_mat, materials, shaders);
        let left_wall = MeshDraw::with_material(square, left_mat, materials, shaders);
        let right_wall = MeshDraw::with_material(square, right_mat, materials, shaders);

        let mut draws = Draws::default();
        draws.push_draw(facing_up(4.0, Vec3::ZERO), &floor, 0);
        draws.push_draw(facing_down(2.0, Vec3::new(-2.0, 4.5, 0.0)), &left_wall, 0);
        draws.push_draw(facing_down(2.0, Vec3::new(2.0, 4.5, 0.0)), &right_wall, 0);

        settle(
            &mut renderer,
            &mut stores,
            viewport,
            looking_down_perspective,
            &draws,
        );
        // Several frames ensure walked BVHs finish uploading across transfer queues.
        for i in 0..8 {
            let data = RenderData {
                reflections: rt_cfg,
                cut: i == 0,
                ..stores.data(viewport, looking_down_perspective, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let hdr = light_read(&renderer);
        let px_left = pixel_of(looking_down_perspective, SIZE, Vec3::new(-0.5, 0.0, 0.0));
        let px_right = pixel_of(looking_down_perspective, SIZE, Vec3::new(0.5, 0.0, 0.0));
        let left = light_mean(&hdr, WIDTH, px_left, 1);
        let right = light_mean(&hdr, WIDTH, px_right, 1);
        assert!(
            left.z > 0.3 && left.z > left.x * 3.0 && left.z > left.y * 3.0,
            "256x256 overhead texture should sample mip >= 2 (blue) under ray cone, got {left:?}"
        );
        assert!(
            right.x > 0.3 && right.x > right.z * 3.0 && right.x > right.y * 3.0,
            "16x16 overhead texture should sample mip 0 (red) under ray cone, got {right:?}"
        );
        shut_down(renderer);
    }

    // Part 2: Hit-roughness regularization (flat floor at 0.12 + curved normal-derivative widening).
    {
        let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
            return;
        };
        renderer.read_light(true);

        let mut stores = Stores {
            // Points straight UP (+Y), so `to_light = -Y`: misses the +Y mirror floor completely
            // and hits the -Y overhead specular targets head-on along the mirror reflection peak.
            lights: vec![RenderLight {
                color: Vec3::splat(0.1),
                ..sun(Vec3::Y, None)
            }],
            ..Stores::default()
        };
        let square = model_square(&mut stores.meshes);
        let ball = sphere(&mut stores.meshes, 0.25, 32, 64);
        let floor_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.045),
            ..Material::default()
        });
        let shiny_mat = stores.materials.add(&Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.045),
            ..Material::default()
        });
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, floor_mat, materials, shaders);
        let flat_target = MeshDraw::with_material(square, shiny_mat, materials, shaders);
        let curved_target = MeshDraw::with_material(ball, shiny_mat, materials, shaders);

        let mut flat_draws = Draws::default();
        flat_draws.push_draw(facing_up(4.0, Vec3::ZERO), &floor, 0);
        flat_draws.push_draw(facing_down(4.0, Vec3::new(0.0, 3.5, 0.0)), &flat_target, 0);

        let mut sphere_draws = Draws::default();
        sphere_draws.push_draw(facing_up(4.0, Vec3::ZERO), &floor, 0);
        sphere_draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 3.75, 0.0)),
            &curved_target,
            0,
        );

        settle(
            &mut renderer,
            &mut stores,
            viewport,
            looking_down_perspective,
            &flat_draws,
        );
        for i in 0..8 {
            let data = RenderData {
                reflections: rt_cfg,
                cut: i == 0,
                ..stores.data(viewport, looking_down_perspective, &flat_draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let flat_hdr = light_read(&renderer);
        assert!(
            flat_hdr.iter().all(|c| c.is_finite()),
            "flat regularized RT reflection contained non-finite pixels"
        );
        let center = [WIDTH / 2, HEIGHT / 2];
        let flat_luma = luminance(light_mean(&flat_hdr, WIDTH, center, 1));
        assert!(
            (10.0..120.0).contains(&flat_luma),
            "flat r=0.045 target should regularize to RT_MIN_HIT_ROUGHNESS=0.12 (~38 luma, not \
             ~1940), got {flat_luma:.4}"
        );

        settle(
            &mut renderer,
            &mut stores,
            viewport,
            looking_down_perspective,
            &sphere_draws,
        );
        for i in 0..8 {
            let data = RenderData {
                reflections: rt_cfg,
                cut: i == 0,
                ..stores.data(viewport, looking_down_perspective, &sphere_draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let sphere_hdr = light_read(&renderer);
        assert!(
            sphere_hdr.iter().all(|c| c.is_finite()),
            "curved regularized RT reflection contained non-finite pixels"
        );
        let sphere_luma = luminance(light_mean(&sphere_hdr, WIDTH, center, 1));
        assert!(
            sphere_luma > 0.02 && sphere_luma < flat_luma * 0.25,
            "curved sphere hit roughness should widen past 0.12 via normal derivatives: \
             sphere_luma={sphere_luma:.4}, flat_luma={flat_luma:.4}"
        );
        shut_down(renderer);
    }
}

/// Ray-traced reflections shade off-frustum point lights beyond the old 256-light fallback cap via
/// the camera-centered world-space light grid and its per-cell top-128 reduction.
pub(crate) fn rt_reflections_shade_more_than_256_off_frustum_point_lights() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];

    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    renderer.read_light(true);

    // 150 very dim decoys co-located with light 300 (stressing the cell's top-128 reduction) plus
    // 150 ring decoys, then light index 300 (past 256) bright green illuminating the off-frustum
    // overhead wall at y = 4.0 while staying out of range of the floor at y = 0.0.
    let mut lights = Vec::with_capacity(301);
    for _ in 0..150 {
        lights.push(RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::new(0.0, 3.4, 0.0),
            direction: Vec3::NEG_Y,
            color: Vec3::splat(0.0001),
            range: Some(2.0),
            shadow_distance: None,
            size: 0.0,
        });
    }
    for i in 0..150u32 {
        let angle = 2.0 * PI * (i as f32) / 150.0;
        lights.push(RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::new(
                4.0 * math::libm::cosf(angle),
                3.4,
                4.0 * math::libm::sinf(angle),
            ),
            direction: Vec3::NEG_Y,
            color: Vec3::splat(0.0001),
            range: Some(2.0),
            shadow_distance: None,
            size: 0.0,
        });
    }
    lights.push(RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(0.0, 3.4, 0.0),
        direction: Vec3::NEG_Y,
        color: Vec3::new(0.0, 12.0, 0.0),
        range: Some(2.0),
        shadow_distance: None,
        size: 0.0,
    });

    let mut stores = Stores {
        lights,
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let floor_mat = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.05),
        ..Material::default()
    });
    let ceiling_mat = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 0.9),
        ..Material::default()
    });
    let (materials, shaders) = (&stores.materials, &mut stores.shaders);
    let floor = MeshDraw::with_material(square, floor_mat, materials, shaders);
    let ceiling = MeshDraw::with_material(square, ceiling_mat, materials, shaders);

    let mut draws = Draws::default();
    draws.push_draw(facing_up(4.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(8.0, 8.0, 1.0),
            Quat::from_rotation_x(FRAC_PI_2),
            Vec3::new(0.0, 4.0, 0.0),
        ),
        &ceiling,
        0,
    );

    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.5, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

    // Without reflections: floor at y = 0 is 3.4 m from light 300 (> 2.0 m range), so dark.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let without = light_read(&renderer);
    let center = [WIDTH / 2, HEIGHT / 2];
    let without_luma = luminance(light_mean(&without, WIDTH, center, 1));
    assert!(
        without_luma < 0.01,
        "floor should be dark without RT reflections, got {without_luma:.4}"
    );

    // With RT reflections: ceiling behind the camera (NO_CLUSTER) is shaded by light index 300 via
    // the world-space light grid, reflecting bright green on the mirror floor.
    let rt_cfg = Some(Reflections {
        ray_traced: true,
        ..Reflections::default()
    });
    // Several frames ensure walked BVHs finish uploading across transfer queues.
    for i in 0..8 {
        let data = RenderData {
            reflections: rt_cfg,
            cut: i == 0,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let with = light_read(&renderer);
    let reflected = light_mean(&with, WIDTH, center, 1);
    assert!(
        reflected.y > 2.0 && reflected.y > reflected.x * 10.0 && reflected.y > reflected.z * 10.0,
        "expected bright green reflection from off-frustum point light #300 via world grid, got \
         {reflected:?}"
    );
    shut_down(renderer);
}

/// A glossy floor, or a ball on a gray one, before a gray wall, a white block and a black one, all
/// unlit, under an even gray sky: what [`rough_reflections_match_paths_traced`] holds.
///
/// The blocks stand on the floor, 1.4 and 0.7 up. The camera looks on from 1.2 up, so the floor runs
/// from 45 degrees to near grazing. A small lamp may hang before the wall, where it hides no floor, or
/// above the view, where the ball shows it.
struct Glossy {
    square: Mesh<PackedVertex>,
    cube: Mesh<PackedVertex>,
    sphere: Mesh<PackedVertex>,
    /// The glossy material, then the wall's, the first block's, the black one's, the lamp's and the
    /// two panes'.
    materials: [gg_renderer::MaterialId; 7],
    trial: Trial,
}

/// What [`against_paths`] draws, and how: a floor of metal of roughness 0.3 by default.
#[derive(Clone, Copy, Debug)]
struct Trial {
    metal: f32,
    roughness: f32,
    /// The lamp's light over the white block's, or 0 for no lamp.
    lamp: f32,
    /// The first block is red, as bright as the wall, not white, and the lamp as red.
    red: bool,
    /// The floor is as bumpy as a street, by its normals.
    bumps: bool,
    /// Two panes hang over the floor, out of view: one that blends, half as bright as the first block,
    /// and red glass over it.
    panes: bool,
    /// The radius of the ball that's glossy in the floor's place, or 0 for none.
    ball: f32,
    moves: Moves,
    size: [u32; 2],
    /// The share of `size` that's drawn.
    scale: f32,
    ray_traced: bool,
    /// About how many rays a frame traces through the scene, or as many as the GPU's may be.
    rays: Option<u32>,
}

impl Default for Trial {
    fn default() -> Self {
        Self {
            metal: 1.0,
            roughness: 0.3,
            lamp: 0.0,
            red: false,
            bumps: false,
            panes: false,
            ball: 0.0,
            moves: Moves::Nothing,
            size: [320, 200],
            scale: 1.0,
            ray_traced: true,
            rays: None,
        }
    }
}

/// What moves as [`against_paths`] draws.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Moves {
    Nothing,
    /// The camera steps aside each frame.
    Camera,
    /// The first block does.
    Block,
    /// The first block does, and only the floor that it uncovered in its last 30 steps counts.
    Behind,
    /// The camera jumped aside 40 frames ago, without a cut.
    Jump,
    /// The first block took its color 40 frames ago, and was as gray as the wall.
    Color,
    /// Nothing, but the view was first drawn 4 frames ago, as after a cut.
    Cut,
}

/// [`Glossy`]'s blocks, from corner to corner: the white or red one, then the black.
const BLOCKS: [[Vec3; 2]; 2] = [
    [Vec3::new(-1.7, 0.0, -1.4), Vec3::new(-0.7, 1.4, -0.4)],
    [Vec3::new(0.5, 0.0, -0.4), Vec3::new(1.5, 0.7, 0.4)],
];

/// How far behind the origin [`Glossy`]'s wall is.
const WALL: f32 = -5.0;

/// Where [`Glossy`]'s ball's middle is.
const ROUND: Vec3 = Vec3::new(0.0, 0.85, 1.6);

impl Glossy {
    fn new(stores: &mut Stores, trial: Trial) -> Self {
        let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [0.3; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        // Each texel tilted its own way, up to 17 degrees across and along.
        let tilts = (0u32..1024 * 1024).map(|i| {
            let mixed = (i ^ (i >> 7)).wrapping_mul(0x9E37_79B1);
            let mixed = (mixed ^ (mixed >> 15)).wrapping_mul(0x85EB_CA77);
            let [x, y] = [mixed >> 24, mixed >> 8 & 255].map(|tilt| 90 + (tilt * 76 / 255) as u8);
            [x, y, 246, 255]
        });
        let tilts: Vec<[u8; 4]> = tilts.collect();
        let bumps = trial.bumps.then(|| {
            let map = Texels::Map(Map::Normal);
            let bumps = (stores.textures).add("bumps", [1024; 2], tilts.as_flattened(), map);
            Sampled::of(bumps.expect("a normal map"))
        });
        let base = if trial.metal > 0.0 { 0.9 } else { 0.0 };
        let glossy = Material {
            base_color: Vec4::new(base, base, base, 1.0),
            workflow: metallic(trial.metal, trial.roughness),
            normal_texture: bumps,
            ..Material::default()
        };
        let unlit = |color: Vec3| Material {
            base_color: color.extend(1.0),
            unlit: true,
            ..Material::default()
        };
        // Of the luminance 1, but the block's as dim as the wall if it's red.
        let red = Vec3::new(4.7037, 0.0, 0.0);
        let (hue, block) = if trial.red {
            (red, red * 0.15)
        } else {
            (Vec3::ONE, Vec3::ONE)
        };
        let glowing = Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            emissive: hue * trial.lamp,
            specular: 0.0,
            ..Material::default()
        };
        let gray = |gray: f32| unlit(Vec3::splat(gray));
        let pane = Material {
            base_color: Vec4::new(1.0, 1.0, 1.0, 0.5),
            alpha: AlphaMode::Blend,
            ..gray(1.0)
        };
        let glass = Material {
            base_color: Vec4::new(1.0, 0.3, 0.3, 1.0),
            transmission: 1.0,
            workflow: metallic(0.0, 0.0),
            ..Material::default()
        };
        Self {
            square: model_square(&mut stores.meshes),
            cube: unit_box(&mut stores.meshes),
            sphere: sphere(&mut stores.meshes, 1.0, 64, 128),
            materials: [
                &glossy,
                &gray(0.15),
                &unlit(block),
                &gray(0.01),
                &glowing,
                &pane,
                &glass,
            ]
            .map(|material| stores.materials.add(material)),
            trial,
        }
    }

    /// Its draws, the first block `slid` across: the scene's instance, so its motion is known. The
    /// block's color is the wall's if it's `faded`.
    fn draws(&self, stores: &mut Stores, slid: f32, faded: bool) -> Draws {
        let wall = Mat4::from_scale_rotation_translation(
            Vec3::new(16.0, 3.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 1.5, WALL),
        );
        let [first, black] = BLOCKS;
        let slid = Vec3::X * slid;
        let [glossy, gray, block, dark, glowing, pane, glass] = self.materials;
        let round = self.trial.ball > 0.0;
        let ball = Mat4::from_scale_rotation_translation(
            Vec3::splat(self.trial.ball),
            Quat::IDENTITY,
            ROUND,
        );
        let hung = if round {
            Vec3::new(0.8, 1.9, 2.6)
        } else {
            Vec3::new(-0.2, 1.0, -1.2)
        };
        let lamp = boxed(hung, hung + Vec3::new(0.25, 0.25, 0.2));
        let hangs = |up: f32| {
            let turned = Quat::from_rotation_x(PI / 2.0);
            Mat4::from_scale_rotation_translation(
                Vec3::new(5.0, 5.0, 1.0),
                turned,
                Vec3::new(0.0, up, 0.0),
            )
        };
        let places = [
            (
                true,
                self.square,
                facing_up(16.0, Vec3::new(0.0, 0.0, 2.9)),
                if round { gray } else { glossy },
            ),
            (true, self.square, wall, gray),
            (
                true,
                self.cube,
                boxed(first[0] + slid, first[1] + slid),
                if faded { gray } else { block },
            ),
            (true, self.cube, boxed(black[0], black[1]), dark),
            (self.trial.lamp > 0.0, self.cube, lamp, glowing),
            (round, self.sphere, ball, glossy),
            (self.trial.panes, self.square, hangs(3.4), pane),
            (self.trial.panes, self.square, hangs(3.6), glass),
        ];
        let mut draws = Draws::default();
        for (id, (shown, mesh, transform, material)) in (1..).zip(places) {
            if !shown {
                continue;
            }
            let draw =
                MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders);
            if id == 3 {
                stores.scene.set(0, transform, &draw, id);
            } else {
                draws.push_draw(transform, &draw, id);
            }
        }
        draws.draw_scene();
        draws
    }

    fn viewpoint(aside: f32) -> Viewpoint {
        Viewpoint {
            position: DVec3::new(f64::from(aside), 1.2, 4.0),
            rotation: Quat::from_rotation_x(-0.25),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        }
    }

    /// Whether what's glossy shows at the middle of pixel `[x, y]` from the viewpoint at 0, the first
    /// block `slid` across: of a ball, its middle 85 in 100, whose outline antialiasing mixes.
    fn shows(&self, [x, y]: [u32; 2], slid: f32) -> bool {
        let viewpoint = Self::viewpoint(0.0);
        let [width, height] = self.trial.size.map(|side| side as f32);
        let up = math::libm::tanf(PI / 6.0);
        let across = ((x as f32 + 0.5) / width * 2.0 - 1.0) * up * width / height;
        let down = (1.0 - (y as f32 + 0.5) / height * 2.0) * up;
        let way = viewpoint.rotation * Vec3::new(across, down, -1.0);
        let eye = viewpoint.position.as_vec3();
        if self.trial.ball > 0.0 {
            let way = way.normalize();
            let to = ROUND - eye;
            return (to - way * to.dot(way)).length() < 0.85 * self.trial.ball;
        }
        let far = -eye.y / way.y;
        let [first, black] = BLOCKS;
        let blocks = [first.map(|corner| corner + Vec3::X * slid), black];
        let hidden = blocks.iter().any(|&[low, high]| {
            let (a, b) = ((low - eye) / way, (high - eye) / way);
            let (near, past) = (a.min(b).max_element(), a.max(b).min_element());
            near < past && near > 0.0 && near < far
        });
        far > 0.0 && (eye + way * far).z > WALL && !hidden
    }
}

/// The light under which [`Strays`] counts a difference as if of this much: a third of the wall's.
const DIM: f32 = 0.05;

/// How far [`Glossy`]'s light in the raster is from the paths', by squares of 8 pixels it fills: the
/// mean of the differences and their sum, as shares of the light, and the difference 95 squares in
/// 100 keep under and the most, as shares of their light or [`DIM`]. Each is the mean of the
/// channels'.
///
/// Then the grain: the mean by which a pixel is off the 3 by 3 round it, as a share of the light.
/// And the most that 999 of 1,000 of the pixels change by between two
/// frames, in levels of 255.
pub(crate) struct Strays {
    pub(crate) mean: f32,
    pub(crate) bias: f32,
    pub(crate) most: f32,
    pub(crate) worst: f32,
    grain: f32,
    pub(crate) flicker: f32,
}

/// [`Strays`] of `trial`, the raster under TAA with the engine's own reflections, traced through
/// the scene if it asks: once settled or, where something moves, as it moves.
fn against_paths(trial: Trial) -> Option<Strays> {
    const SQUARE: u32 = 8;
    /// A step of what moves, in world units a frame: 2 pixels or so of 200 lines.
    const STEP: f32 = 0.03;
    /// How far the view jumps.
    const JUMP: f32 = 1.5;
    /// Frames drawn before a jump or a change of color, and from it on.
    const JUMPS: [u32; 2] = [60, 40];
    let frames = match trial.moves {
        Moves::Nothing => 200,
        Moves::Camera | Moves::Block | Moves::Behind => 100,
        Moves::Jump | Moves::Color => JUMPS[0] + JUMPS[1],
        Moves::Cut => 4,
    };
    let [width, height] = trial.size;
    let mut renderer = renderer_tracing(width, height, trial.rays)?;
    renderer.read_light(true);
    let mut stores = Stores::default();
    let glossy = Glossy::new(&mut stores, trial);
    let viewport = filling(trial.size);
    let at = |frame: u32| {
        // Up to where it stops, the last frame's place.
        let gone = (frame as f32 - (frames - 1) as f32) * STEP;
        match trial.moves {
            Moves::Nothing | Moves::Cut => (0.0, 0.0),
            Moves::Camera => (gone, 0.0),
            Moves::Block | Moves::Behind => (0.0, gone),
            Moves::Jump if frame < JUMPS[0] => (JUMP, 0.0),
            Moves::Jump | Moves::Color => (0.0, 0.0),
        }
    };
    let (aside, slid) = at(0);
    let fades = |frame: u32| trial.moves == Moves::Color && frame < JUMPS[0];
    let draws = glossy.draws(&mut stores, slid, fades(0));
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        Glossy::viewpoint(aside),
        &draws,
    );
    let mut shown: [Vec<Vec3>; 2] = Default::default();
    for frame in 0..frames {
        let (aside, slid) = at(frame);
        let draws = glossy.draws(&mut stores, slid, fades(frame));
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            render_scale: trial.scale,
            reflections: Some(Reflections {
                ray_traced: trial.ray_traced,
                ..Reflections::default()
            }),
            ..stores.data(viewport, Glossy::viewpoint(aside), &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame + 2 >= frames {
            shown.swap(0, 1);
            shown[1] = light_read(&renderer);
        }
    }
    let draws = glossy.draws(&mut stores, 0.0, false);
    let view = (viewport, Glossy::viewpoint(0.0), &draws);
    // Nothing is brighter than the brightest light, so a pixel that is comes of a write the driver
    // lost, as KosmicKrisp's may be in a frame of some thousands. That reference is traced again.
    let brightest = 5.0 * trial.lamp.max(1.0);
    let paths = (0..3)
        .map(|_| traced_light(&mut renderer, &mut stores, view, 1024, 1))
        .find(|paths| paths.iter().all(|light| light.max_element() < brightest))
        .expect("a reference with no broken pixel");
    shut_down(renderer);
    let uncovered = |pixel| (1..=30).any(|steps| !glossy.shows(pixel, -(steps as f32) * STEP));
    let strays = Strays::of(&shown, &paths, trial.size, SQUARE, |pixel| {
        glossy.shows(pixel, 0.0) && (trial.moves != Moves::Behind || uncovered(pixel))
    });
    let dump = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    for (what, light) in [("raster", &shown[1]), ("paths", &paths)] {
        let Trial {
            metal,
            roughness,
            moves,
            ..
        } = trial;
        let name = format!("rough_{metal}_{roughness}_{moves:?}_{what}.pfm");
        write_pfm(&dump.join(name), trial.size, light);
    }
    println!("{trial:?}: {strays}");
    Some(strays)
}

impl Strays {
    /// Those of the last of the two frames `shown` from `paths`, over the squares `side` pixels wide
    /// whose every pixel `counts`.
    pub(crate) fn of(
        shown: &[Vec<Vec3>; 2],
        paths: &[Vec3],
        [width, height]: [u32; 2],
        side: u32,
        counts: impl Fn([u32; 2]) -> bool,
    ) -> Self {
        let gray = |light: Vec3| light.element_sum() / 3.0;
        let at = |[x, y]: [u32; 2]| (y * width + x) as usize;
        let (mut offs, mut changes) = (Vec::new(), Vec::new());
        let (mut off, mut bias, mut lit) = (0.0, 0.0, 0.0);
        let mut grain = 0.0;
        for square in 0..(width / side) * (height / side) {
            let corner = [square % (width / side), square / (width / side)].map(|at| at * side);
            let pixels = (0..side * side).map(|i| [corner[0] + i % side, corner[1] + i / side]);
            if !pixels.clone().all(&counts) {
                continue;
            }
            let mean = |light: &[Vec3]| {
                pixels.clone().map(|pixel| light[at(pixel)]).sum::<Vec3>() / (side * side) as f32
            };
            let (raster, traced) = (mean(&shown[1]), mean(paths));
            let (strays, light) = (raster - traced, gray(traced));
            let share = gray(strays.abs()) / light.max(DIM);
            offs.push(if gray(strays) < 0.0 { -share } else { share });
            off += gray(strays.abs());
            bias += gray(strays);
            lit += light;
            for pixel in pixels {
                changes.push(
                    (level(gray(shown[0][at(pixel)])) - level(gray(shown[1][at(pixel)]))).abs(),
                );
                let [x, y] = pixel;
                // One at the square's edge has pixels round it that may not count.
                if [x, y]
                    .iter()
                    .any(|at| at.is_multiple_of(side) || at % side == side - 1)
                {
                    continue;
                }
                let light = &shown[1];
                let round = (0..9).map(|i| gray(light[at([x + i % 3 - 1, y + i / 3 - 1])]));
                let inner = ((side - 2) * (side - 2)) as f32;
                grain += (gray(light[at(pixel)]) - round.sum::<f32>() / 9.0).abs() / inner;
            }
        }
        let worst =
            (offs.iter().copied()).fold(0.0, |a: f32, b| if b.abs() > a.abs() { b } else { a });
        offs.iter_mut().for_each(|off| *off = off.abs());
        offs.sort_by(f32::total_cmp);
        changes.sort_by(f32::total_cmp);
        Self {
            mean: off / lit,
            bias: bias / lit,
            most: offs[offs.len() * 95 / 100],
            worst,
            grain: grain / lit,
            flicker: changes[changes.len() * 999 / 1000],
        }
    }
}

impl std::fmt::Display for Strays {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [mean, bias, most, worst, grain] =
            [self.mean, self.bias, self.most, self.worst, self.grain].map(|share| 100.0 * share);
        write!(
            f,
            "off {mean:.2}%, bias {bias:+.2}%, 95 in 100 {most:.2}%, worst {worst:+.2}%, grain \
             {grain:.2}%, flicker {:.2} levels",
            self.flicker
        )
    }
}

/// The most of each of [`Strays`]'s shares and levels a trial may show; a moving one's flicker is
/// its motion, so none is held there.
struct Bounds {
    mean: f32,
    bias: f32,
    most: f32,
    worst: f32,
    grain: f32,
    flicker: f32,
}

/// Holds each of `trials` to its bounds, or the first alone on lavapipe, where each takes about 20 s
/// and the first runs all their shaders.
fn hold(trials: &[(Trial, Bounds)]) {
    for (index, (trial, bounds)) in trials.iter().enumerate() {
        if index > 0 && on_lavapipe() {
            return;
        }
        let Some(strays) = against_paths(*trial) else {
            return;
        };
        let within = strays.mean < bounds.mean
            && strays.bias.abs() < bounds.bias
            && strays.most < bounds.most
            && strays.worst.abs() < bounds.worst
            && strays.grain < bounds.grain
            && strays.flicker < bounds.flicker;
        assert!(within, "{trial:?}: {strays}");
    }
}

/// Rough reflections match paths traced.
///
/// Under TAA, what's glossy in [`Glossy`] shows the paths' light: at the blocks' feet, where a
/// reflection sharpens, at a glance, where it stretches, under a lamp, under panes that rays pass,
/// and round a ball. It holds still, drawn at the view's size or below. A mirror's stays as sharp as
/// its rays, whatever the frames held. Without rays through the scene, more is off where the view
/// shows nothing, but the blocks still meet their reflections.
///
/// A lamp 100 times as bright as white is 5 to 8% dim, most of it by antialiasing, which weighs
/// light by 1 / (1 + its luminance). On bumps, few rays find it, and it's blotched, but its blotches
/// hold still.
pub(crate) fn rough_reflections_match_paths_traced() {
    let floor = Trial::default();
    let lit = Trial {
        lamp: 10.0,
        ..floor
    };
    let ball = Trial {
        ball: 0.25,
        size: [1280, 800],
        ..floor
    };
    let bounds = |mean, bias, most, worst, flicker| Bounds {
        mean,
        bias,
        most,
        worst,
        grain: 1.0,
        flicker,
    };
    let dark = Trial {
        ray_traced: false,
        ..floor
    };
    hold(&[
        (lit, bounds(0.02, 0.018, 0.06, 0.3, 1.0)),
        (
            Trial {
                roughness: 0.045,
                ..floor
            },
            bounds(0.006, 0.006, 0.02, 0.15, 0.5),
        ),
        (
            Trial {
                roughness: 0.1,
                ..lit
            },
            bounds(0.02, 0.018, 0.05, 0.3, 1.5),
        ),
        (
            Trial {
                roughness: 0.5,
                ..lit
            },
            bounds(0.02, 0.018, 0.06, 0.3, 1.0),
        ),
        (
            Trial {
                panes: true,
                ..floor
            },
            // One square at a block's foot is 23 to 32% off, by which random numbers the rays take.
            bounds(0.02, 0.018, 0.06, 0.4, 1.0),
        ),
        (
            Trial { metal: 0.0, ..lit },
            bounds(0.022, 0.018, 0.045, 0.3, 1.0),
        ),
        (
            Trial {
                scale: 0.6,
                ..floor
            },
            bounds(0.018, 0.018, 0.045, 0.45, 1.0),
        ),
        (
            Trial {
                lamp: 100.0,
                ..floor
            },
            bounds(0.075, 0.065, 0.19, 0.5, 2.0),
        ),
        (
            Trial {
                bumps: true,
                lamp: 100.0,
                ..floor
            },
            bounds(0.16, 0.11, 0.39, 0.8, 6.0),
        ),
        (
            Trial {
                roughness: 0.25,
                ..ball
            },
            bounds(0.006, 0.005, 0.015, 0.03, 0.5),
        ),
        (
            Trial {
                roughness: 0.1,
                lamp: 100.0,
                ..ball
            },
            bounds(0.12, 0.12, 0.11, 0.3, 4.0),
        ),
        (
            Trial {
                roughness: 0.1,
                ..dark
            },
            bounds(0.018, 0.018, 0.1, 0.9, 1.5),
        ),
        (dark, bounds(0.024, 0.018, 0.09, 0.4, 1.0)),
    ]);
}

/// Rough reflections follow the view and what moves or changes, as near the paths as a history can,
/// and without grain.
///
/// [`Glossy`]'s camera or first block steps about 1.3 pixels a frame, and the light of the last frame
/// is held to the paths' of that moment. Or the view jumped or the block turned red 40 frames ago,
/// as bright as it was, or the view was first drawn 4 frames ago. A history held whole left 5 to 6%
/// of the light off as the view or the block moved, and one held by its brightness alone, 6% after
/// the block's color changed. Without one, the grain is 3 times as much.
///
/// The floor that the block uncovered counts by itself too. While its rays took the wall's colors
/// from beside where the block had stood, with the block's mixed in, it was 15% too bright.
///
/// A view of more pixels spreads each lobe over more, whose rays are then due as seldom as every 8th
/// frame. And a budget too small for a sharp floor's rays has each pixel take its neighbors'.
pub(crate) fn rough_reflections_follow_what_moves() {
    let trial = |moves, roughness, red| Trial {
        moves,
        roughness,
        red,
        ..Trial::default()
    };
    let bounds = |mean, most, grain| Bounds {
        mean,
        bias: 0.018,
        most,
        worst: f32::INFINITY,
        grain,
        flicker: f32::INFINITY,
    };
    hold(&[
        (trial(Moves::Block, 0.3, false), bounds(0.035, 0.14, 0.007)),
        (
            Trial {
                size: [640, 400],
                ..trial(Moves::Behind, 0.15, false)
            },
            Bounds {
                worst: 0.05,
                ..bounds(0.01, 0.03, 0.005)
            },
        ),
        (trial(Moves::Camera, 0.3, false), bounds(0.015, 0.08, 0.005)),
        (trial(Moves::Camera, 0.1, false), bounds(0.012, 0.07, 0.006)),
        (
            trial(Moves::Block, 0.045, false),
            bounds(0.019, 0.06, 0.012),
        ),
        (trial(Moves::Jump, 0.3, true), bounds(0.028, 0.13, 0.0075)),
        (trial(Moves::Color, 0.3, true), bounds(0.038, 0.25, 0.0075)),
        (trial(Moves::Cut, 0.3, false), bounds(0.02, 0.07, 0.012)),
        (
            Trial {
                size: [1280, 800],
                ..trial(Moves::Camera, 0.3, false)
            },
            bounds(0.015, 0.06, 0.006),
        ),
        (
            Trial {
                rays: Some(2_000),
                ..trial(Moves::Camera, 0.1, false)
            },
            bounds(0.025, 0.13, 0.012),
        ),
    ]);
}
