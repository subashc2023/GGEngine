//! GPU tests for TAA, TAAU, and SMAA.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::FRAC_PI_4;
use std::f32::consts::PI;
use std::f32::consts::SQRT_2;
use std::time::Duration;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_gpu::harness;
use gg_renderer::{
    AlphaMode, AmbientOcclusion, Antialiasing, Births, Blend, BounceLight, Bursts, ColorGrading,
    DepthOfField, Draws, Emission, EmitterShape, Fog, Line, Material, Mesh, MeshDraw, Meshes,
    Mipmaps, ModelMesh, MotionBlur, Particles, Projection, Reflections, RenderData, RenderLight,
    RenderLightKind, Renderer, Sampled, Sampler, Settings, Shader, SkyImage, Sprite, Texels,
    Tonemapper, Tracing, Viewpoint,
};

use crate::occlusion_reflections::reflection_scene;
use crate::post::focus_scene;
use crate::support::*;

/// The antialiasing tests' light, from the upper left, in front.
fn front_light() -> RenderLight {
    RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(1.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(4.0),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }
}

/// The antialiasing tests' viewpoint, `moved` from 4 in front of the origin, a quarter turn
/// across: about 19 pixels a unit there at 64 a side.
fn seeing_from(moved: Vec3) -> Viewpoint {
    Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0) + moved.as_dvec3(),
        projection: Projection::Perspective {
            fov: PI / 4.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    }
}

/// `pixels`, `size` a side, averaged down `by` each way in linear light, as that many samples a
/// pixel show it.
fn averaged_down(pixels: &[u8], size: u32, by: u32) -> Vec<u8> {
    let small = size / by;
    let mut averaged = Vec::with_capacity((small * small * 4) as usize);
    for y in 0..small {
        for x in 0..small {
            for channel in 0..4 {
                let mut sum = 0.0;
                for dy in 0..by {
                    for dx in 0..by {
                        let at = ((y * by + dy) * size + x * by + dx) * 4 + channel;
                        sum += decoded(pixels[at as usize]);
                    }
                }
                averaged.push(encoded(sum / (by * by) as f32));
            }
        }
    }
    averaged
}

/// The side of the view [`edges_seen`] draws, at its own size.
const EDGES_SIZE: u32 = 64;

/// `frames` frames of a lit sphere and a turned square, [`EDGES_SIZE`] times `scale` a side.
///
/// Their edges are at every angle, under a canvas square 12 pixels a side, 8 from the bottom left
/// at scale 1.
fn edges_seen(scale: u32, antialiasing: Antialiasing, frames: usize) -> Vec<Vec<u8>> {
    edges_seen_at(scale, 1.0, antialiasing, frames)
}

/// [`edges_seen`], rendered at `render_scale`.
fn edges_seen_at(
    scale: u32,
    render_scale: f32,
    antialiasing: Antialiasing,
    frames: usize,
) -> Vec<Vec<u8>> {
    let size = EDGES_SIZE * scale;
    let mut renderer = renderer(size, size);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let sphere = sphere(&mut stores.meshes, 0.6, 24, 48);
    let material = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    });
    let ball = MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let turned = Mat4::from_scale_rotation_translation(
        Vec3::splat(1.3),
        Quat::from_rotation_z(0.35),
        Vec3::new(-0.5, 0.35, 0.0),
    );
    draws.push(square, flat, turned, Vec4::new(0.85, 0.85, 0.95, 1.0));
    draws.push_draw(Mat4::from_translation(Vec3::new(0.45, -0.3, 0.6)), &ball, 0);
    let mut canvas = Draws::default();
    let placed = Mat4::from_scale(Vec3::new(scale as f32, scale as f32, 1.0))
        * Mat4::from_translation(Vec3::new(14.0, 14.0, 0.0))
        * Mat4::from_scale(Vec3::new(12.0, 12.0, 1.0));
    let green = Sprite {
        color: Vec4::new(0.1, 0.8, 0.2, 1.0),
        ..Sprite::default()
    };
    canvas.push_sprite(placed, green);
    stores.lights = vec![front_light()];
    let (viewport, viewpoint) = (filling([size, size]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut drawn = Vec::new();
    for _ in 0..frames {
        let data = RenderData {
            antialiasing,
            render_scale,
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        drawn.push(frame_pixels(&mut renderer));
    }
    shut_down(renderer);
    drawn
}

/// [`edges_seen`] by TAA against its reference of frames 1, 2, 4 and 16.
///
/// By the 16th frame, the view is nearer the 4-times view averaged down than the unaliased view.
/// The canvas is unaliased.
pub(crate) fn antialiasing_smooths_edges_frame_by_frame() {
    const SIZE: u32 = EDGES_SIZE;
    const LARGER: u32 = 4;
    const SHOWN: [usize; 4] = [1, 2, 4, 16];
    let antialiased = edges_seen(1, Antialiasing::Taa, 16);
    let shown = SHOWN.map(|frame| antialiased[frame - 1].as_slice());
    compare(
        "antialiased",
        SIZE * SHOWN.len() as u32,
        SIZE,
        &side_by_side_of(&shown, SIZE, SIZE),
    );
    let aliased = edges_seen(1, Antialiasing::None, 1).remove(0);
    let larger = edges_seen(LARGER, Antialiasing::None, 1).remove(0);
    let truth = averaged_down(&larger, SIZE * LARGER, LARGER);
    let last = &antialiased[15];
    let (resolved, drawn) = (
        linear_distance(last, &truth),
        linear_distance(&aliased, &truth),
    );
    assert!(
        resolved < 0.6 * drawn,
        "the 16th frame is {resolved} from the view averaged down, and the view without \
         antialiasing {drawn}"
    );
    let canvas = |frame: &[u8]| region(frame, SIZE, [8, SIZE - 20], [12, 12]);
    assert!(
        canvas(last) == canvas(&aliased),
        "the canvas shows as it does without antialiasing"
    );
}

/// The side of [`ball_circled`]'s view.
const CIRCLED_SIZE: u32 = 160;

/// How far a view circling a flat ball at the origin lies from how much of each pixel the ball
/// covers, at each of `circling` frames that turn it `turn` radians and `still` frames after.
///
/// The ball's edge stays where it is as the view circles, while its surface turns under it, as a
/// character's does under a camera round it. Each distance is the root mean square over the pixels
/// that the edge crosses, in shares of a pixel.
fn ball_circled(
    antialiasing: Antialiasing,
    render_scale: f32,
    turn: f32,
    [circling, still]: [usize; 2],
) -> Vec<f32> {
    const LARGER: u32 = 8;
    let seeing = |frame: usize| {
        let yaw = Quat::from_rotation_y(turn * frame.min(circling) as f32);
        Viewpoint {
            position: (yaw * Vec3::new(0.0, 0.0, 4.0)).as_dvec3(),
            rotation: yaw,
            ..seeing_from(Vec3::ZERO)
        }
    };
    let drawn = |scale: u32, antialiasing, render_scale, frames: usize| {
        let size = CIRCLED_SIZE * scale;
        let mut renderer = renderer(size, size);
        let mut stores = Stores::default();
        let mut draws = Draws::default();
        let (ball, material) = (
            sphere(&mut stores.meshes, 0.9, 96, 192),
            stores.materials.add(&Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                emissive: Vec3::splat(0.6),
                ..Material::default()
            }),
        );
        let ball = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::IDENTITY, &ball, 0);
        let viewport = filling([size, size]);
        settle(&mut renderer, &mut stores, viewport, seeing(0), &draws);
        let seen: Vec<_> = (0..frames)
            .map(|frame| {
                let data = RenderData {
                    antialiasing,
                    render_scale,
                    ..stores.data(viewport, seeing(frame), &draws)
                };
                render_without_ui(&mut renderer, data);
                frame_pixels(&mut renderer)
            })
            .collect();
        shut_down(renderer);
        seen
    };
    let larger = drawn(LARGER, Antialiasing::None, 1.0, 1).remove(0);
    let truth = averaged_down(&larger, CIRCLED_SIZE * LARGER, LARGER);
    let green = |frame: &[u8], at: usize| decoded(frame[at * 4 + 1]);
    let middle = (CIRCLED_SIZE * CIRCLED_SIZE / 2 + CIRCLED_SIZE / 2) as usize;
    let (outside, inside) = (green(&truth, 0), green(&truth, middle));
    let covered = |frame: &[u8], at: usize| (green(frame, at) - outside) / (inside - outside);
    let edge: Vec<usize> = (0..(CIRCLED_SIZE * CIRCLED_SIZE) as usize)
        .filter(|&at| (0.02..0.98).contains(&covered(&truth, at)))
        .collect();
    assert!(edge.len() > 200, "{} pixels on the edge", edge.len());
    drawn(1, antialiasing, render_scale, circling + still)
        .iter()
        .map(|frame| {
            let off = edge
                .iter()
                .map(|&at| covered(frame, at) - covered(&truth, at));
            (off.map(|off| off * off).sum::<f32>() / edge.len() as f32).sqrt()
        })
        .collect()
}

/// A ball's edge under a view circling it, at three speeds, comes out nearer how much of each pixel
/// the ball covers than without antialiasing. Within a cycle of the offsets after the view stops,
/// it's as near as it gets.
pub(crate) fn antialiasing_keeps_a_rounded_edge_smooth_as_the_view_circles_it() {
    const CIRCLING: usize = 32;
    let aliased = ball_circled(Antialiasing::None, 1.0, 0.0, [0, 1])[0];
    for (turn, render_scale, share) in [
        (0.007, 1.0, 0.6),
        (0.027, 1.0, 0.6),
        (0.08, 1.0, 0.8),
        (0.027, 0.75, 0.9),
    ] {
        let off = ball_circled(Antialiasing::Taa, render_scale, turn, [CIRCLING, 48]);
        let circling = off[CIRCLING / 2..CIRCLING].iter().sum::<f32>() / (CIRCLING / 2) as f32;
        let cycle = if render_scale < 1.0 { 16 } else { 8 };
        let (soon, last) = (off[CIRCLING + cycle], off[CIRCLING + 47]);
        let what = format!("turning {turn} a frame at a render scale of {render_scale}");
        assert!(
            circling < share * aliased,
            "{what}, the edge is {circling} off, and {aliased} without antialiasing"
        );
        assert!(
            soon < 1.2 * last && last < 0.4 * aliased,
            "{what}, the edge is {soon} off {cycle} frames after the stop, and {last} at last"
        );
    }
}

/// What the antialiasing tests move.
#[derive(Clone, Copy, Debug)]
enum Moved {
    /// A sphere of the model shader drawn by its indices.
    Indices,
    /// The sphere cut into meshlets, drawn into the visibility buffer and shaded from it.
    Meshlets,
    /// A square of a game's shader that returns its motion, `moving.slang`.
    Game,
}

impl Moved {
    /// Its draw, added to `stores`, and shape: a sphere, or a square 1.3 across turned so its edges
    /// cross the pixels aslant.
    fn draw(self, stores: &mut Stores) -> (MeshDraw, Mat4) {
        let draw = match self {
            Self::Indices | Self::Meshlets => {
                let (vertices, indices) = sphere_of(0.8, 24, 48);
                let packed = ModelMesh::pack("sphere", &vertices, indices, Vec::new());
                let mut packed = packed.expect("a mesh");
                if matches!(self, Self::Meshlets) {
                    cut_meshlets(&mut packed);
                }
                let mesh = stores.meshes.add_model("sphere", &packed).expect("a mesh");
                let material = stores.materials.add(&Material {
                    base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
                    workflow: metallic(0.0, 0.5),
                    ..Material::default()
                });
                MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
            }
            Self::Game => {
                let moving = (stores.shaders)
                    .add::<[f32; 3], Vec4>("moving", &shader("moving.slang"), Blend::Opaque)
                    .expect("a shader");
                let square = square(&mut stores.meshes);
                MeshDraw::new(square, moving, Vec4::new(0.85, 0.85, 0.95, 1.0))
            }
        };
        let shape = match self {
            Self::Indices | Self::Meshlets => Mat4::IDENTITY,
            Self::Game => Mat4::from_scale_rotation_translation(
                Vec3::splat(1.3),
                Quat::from_rotation_z(0.35),
                Vec3::ZERO,
            ),
        };
        (draw, shape)
    }
}

/// A scene instance moving with the camera resolves as though both stood still.
///
/// It is within 0.0015 of the still view on average. Taken as still in the world, it's 0.004 off.
/// This holds for each [`Moved`].
pub(crate) fn antialiasing_follows_what_moves() {
    const SIZE: u32 = 64;
    const FRAMES: u32 = 20;
    let step = Vec3::new(0.21, 0.13, -0.05);
    let render = |moved: Moved, moving: bool| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let (draw, shape) = moved.draw(&mut stores);
        stores.lights = vec![front_light()];
        // The frame's camera and instance, from their start; still ones where the moving ones end.
        let at = |frame: u32| step * if moving { frame } else { FRAMES - 1 } as f32;
        let placed = |frame| Mat4::from_translation(at(frame)) * shape;
        let mut draws = Draws::default();
        draws.draw_scene();
        let viewport = filling([SIZE, SIZE]);
        stores.scene.set(0, placed(0), &draw, 1);
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            seeing_from(at(0)),
            &draws,
        );
        for frame in 0..FRAMES {
            stores.scene.set(0, placed(frame), &draw, 1);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, seeing_from(at(frame)), &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    for moved in [Moved::Indices, Moved::Meshlets, Moved::Game] {
        let (moving, still) = (render(moved, true), render(moved, false));
        let apart = linear_distance(&moving, &still);
        assert!(
            apart < 0.0015,
            "{moved:?}: the view moving is {apart} from the view standing still"
        );
    }
}

/// A scene 1,000 km out draws each frame as at the world's origin, within rounding.
///
/// It is drawn from a near origin with fog, ambient occlusion, TAA, motion blur and particles. The
/// view and a sphere move. This holds through the origin's move halfway.
pub(crate) fn a_far_scene_draws_as_at_the_origin_through_its_origins_move() {
    const SIZE: u32 = 96;
    const FRAMES: u32 = 12;
    const MOVED_AT: u32 = 6;
    let fire = Emission {
        shape: EmitterShape::Sphere { radius: 0.15 },
        speed: [0.1, 0.4],
        lifetime: [0.5, 0.9],
        spin: [0.0; 2],
        acceleration: Vec3::new(0.0, 3.0, 0.0),
        drag: 1.5,
        size: [0.25, 0.1],
        color: [
            Vec4::new(4.0, 1.6, 0.4, 0.8),
            Vec4::new(1.5, 0.2, 0.05, 0.0),
        ],
        texture: None,
        cells: [1, 1],
        additive: true,
        lit: false,
        stretch: 0.0,
        softness: 0.0,
    };
    // Each frame's pixels of the scene at `far`, drawn from `origins[0]` until `MOVED_AT`, then
    // `origins[1]`.
    let render = |far: DVec3, origins: [DVec3; 2]| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let (ball, _) = Moved::Indices.draw(&mut stores);
        let plate = model_square(&mut stores.meshes);
        let white = stores.materials.add(&Material {
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        });
        let floor = MeshDraw::with_material(plate, white, &stores.materials, &mut stores.shaders);
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        stores.lights = vec![front_light()];
        // A uniform sky, whose light ambient occlusion darkens.
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [1.0; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 0.6,
            rotation: 0.0,
        });
        stores.ambient_occlusion = Some(AmbientOcclusion::default());
        let viewport = filling([SIZE, SIZE]);
        let origin = |frame: u32| origins[usize::from(frame >= MOVED_AT)];
        // Where `at`, from the scene's own origin, is from the frame's.
        let from_origin = |frame: u32, at: Vec3| (far + at.as_dvec3() - origin(frame)).as_vec3();
        let viewpoint = |frame: u32| Viewpoint {
            position: far
                + DVec3::new(0.0, 1.0, 4.0)
                + DVec3::new(0.03, 0.01, -0.02) * f64::from(frame),
            rotation: Quat::from_rotation_x(-0.2),
            projection: Projection::Perspective {
                fov: FRAC_PI_4,
                near: 0.5,
            },
        };
        let fog = Fog {
            density: 0.08,
            falloff: 0.5,
            height: (far.y + 0.5) as f32,
            luminance: 0.3,
            ..Fog::default()
        };
        let fire_at = |frame| Mat4::from_translation(from_origin(frame, Vec3::new(-0.9, 0.2, 0.0)));
        // The scene, and a wall of pushed stripes behind. Only the camera's motion blurs the wall.
        let stripes = |frame: u32| {
            let mut draws = Draws::default();
            draws.draw_scene();
            for stripe in -12..12 {
                let at = from_origin(frame, Vec3::new(0.1 + 0.2 * stripe as f32, 1.5, -1.5));
                let at = Mat4::from_scale_rotation_translation(
                    Vec3::new(0.2, 3.0, 1.0),
                    Quat::IDENTITY,
                    at,
                );
                let shade = if stripe % 2 == 0 { 0.5 } else { 0.05 };
                draws.push(square, flat, at, Vec4::new(shade, shade, shade * 1.2, 1.0));
            }
            draws
        };
        let draws = |frame: u32| {
            let mut draws = stripes(frame);
            let at = fire_at(frame);
            let births = Births {
                first: u64::from(frame) * 4,
                count: 4,
                time: f64::from(frame) - 0.75,
                every: 0.25,
                from: at,
                to: at,
                along: 0.25,
                step: 0.25,
            };
            draws.push_particles(Particles {
                id: 1,
                fresh: false,
                most: 64,
                now: f64::from(frame),
                tick: 1.0 / 64.0,
                births,
                bursts: Bursts::none(at),
                emission: fire,
            });
            draws
        };
        let mut drawn = Vec::new();
        for frame in 0..FRAMES {
            let ball_at = Vec3::new(0.2 + 0.02 * frame as f32, 0.4, 0.0);
            stores.scene.set(
                0,
                Mat4::from_translation(from_origin(frame, ball_at)),
                &ball,
                1,
            );
            // The floor, still, set as it comes and again as the origin moves.
            if frame == 0 || frame == MOVED_AT {
                let at = facing_up(6.0, from_origin(frame, Vec3::ZERO));
                stores.scene.set(1, at, &floor, 2);
            }
            if frame == 0 {
                // Frames until the meshes are drawable. The count differs between renders, so
                // they keep nothing for the next frame, and the frames compared follow from none.
                let settling = stripes(0);
                let settled = (0..200).any(|_| {
                    let data = RenderData {
                        origin: origin(0),
                        ambient_occlusion: None,
                        ..stores.data(viewport, viewpoint(0), &settling)
                    };
                    render_without_ui(&mut renderer, data);
                    renderer.streaming().is_empty()
                });
                assert!(settled, "still streaming after 200 frames");
            }
            let draws = draws(frame);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                motion_blur: Some(MotionBlur { shutter: 0.5 }),
                fog: Some(fog),
                origin: origin(frame),
                ..stores.data(viewport, viewpoint(frame), &draws)
            };
            render_without_ui(&mut renderer, data);
            drawn.push(frame_pixels(&mut renderer));
        }
        shut_down(renderer);
        drawn
    };
    let at_the_origin = render(DVec3::ZERO, [DVec3::ZERO; 2]);
    let far = DVec3::new(1.0e6 + 0.3, 1024.0, -1.0e6 - 0.7);
    let first = DVec3::new(1_000_448.0, 1024.0, -1_000_448.0);
    let moved = first + DVec3::new(1024.0, 0.0, 0.0);
    let far_out = render(far, [first, moved]);
    // Within the rounding of points 1,500 or so from their origin: 0.0005 apart on average, and a
    // few pixels. Leaving one kept state as it was puts the move's frame 0.0038 apart (motion),
    // 0.015 (TAA's history), 0.02 (motion blur's) or 26 pixels (particles).
    for (frame, (near, far)) in at_the_origin.iter().zip(&far_out).enumerate() {
        let apart = linear_distance(near, far);
        let off = (near.chunks(4).zip(far.chunks(4)))
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 32))
            .count();
        assert!(
            apart < 0.001 && off <= 12,
            "frame {frame}: {apart} apart, {off} pixels off by more than 32"
        );
    }
}

/// A plate crossing a still view, antialiased, against its reference.
///
/// It leaves no trail 2 pixels from it. No pixel is outside the range of the clear color and the
/// plate, as a filter's undershoot would be.
pub(crate) fn antialiasing_leaves_no_trail() {
    leaves_no_trail(1.0, "antialiased_motion");
}

/// [`antialiasing_leaves_no_trail`]'s plate, drawn at half the view's size and upscaled by TAA,
/// against its reference: no trail 2 pixels from it, and no undershoot.
pub(crate) fn antialiasing_upscaling_leaves_no_trail() {
    leaves_no_trail(0.5, "antialiased_upscaled_motion");
}

/// [`antialiasing_leaves_no_trail`]'s test, TAA drawing at `render_scale`, against reference
/// `reference`. Where the plate is comes from views drawn at their own size.
fn leaves_no_trail(render_scale: f32, reference: &str) {
    const SIZE: u32 = 64;
    const FRAMES: usize = 16;
    const SHOWN: [usize; 4] = [4, 8, 12, 16];
    let render = |antialiasing: Antialiasing, frames: std::ops::Range<usize>| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let plate = model_square(&mut stores.meshes);
        let material = stores.materials.add(&Material {
            base_color: Vec4::new(0.95, 0.9, 0.6, 1.0),
            workflow: metallic(0.0, 0.7),
            ..Material::default()
        });
        // No lights, so it's one color wherever it is.
        let draw = MeshDraw::with_material(plate, material, &stores.materials, &mut stores.shaders);
        let placed = |frame: usize| {
            let at = Vec3::new(-1.6 + 0.15 * frame as f32, 0.1, 0.0);
            Mat4::from_scale_rotation_translation(Vec3::ONE, Quat::from_rotation_z(0.2), at)
        };
        let mut draws = Draws::default();
        draws.draw_scene();
        let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
        stores.scene.set(0, placed(frames.start), &draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let mut drawn = Vec::new();
        for frame in frames {
            stores.scene.set(0, placed(frame), &draw, 1);
            let antialiased = antialiasing == Antialiasing::Taa;
            let data = RenderData {
                antialiasing,
                render_scale: if antialiased { render_scale } else { 1.0 },
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            drawn.push(frame_pixels(&mut renderer));
        }
        shut_down(renderer);
        drawn
    };
    let antialiased = render(Antialiasing::Taa, 1..FRAMES + 1);
    let shown = SHOWN.map(|frame| antialiased[frame - 1].as_slice());
    compare(
        reference,
        SIZE * SHOWN.len() as u32,
        SIZE,
        &side_by_side_of(&shown, SIZE, SIZE),
    );
    // Where the plate is in the last frame, and was in the fourth, unaliased.
    let now = render(Antialiasing::None, FRAMES..FRAMES + 1).remove(0);
    let then = render(Antialiasing::None, 4..5).remove(0);
    let last = &antialiased[FRAMES - 1];
    let clear = |frame: &[u8], [x, y]: [i32; 2]| {
        let inside = (0..SIZE as i32).contains(&x) && (0..SIZE as i32).contains(&y);
        !inside || close(pixel_at(frame, SIZE, [x as u32, y as u32]), CLEARED)
    };
    let (mut left, mut trailing) = (0, Vec::new());
    for y in 0..SIZE as i32 {
        for x in 0..SIZE as i32 {
            // Two or more from where the plate is now.
            let away = (-2..=2).all(|dy| (-2..=2).all(|dx| clear(&now, [x + dx, y + dy])));
            if !away || clear(&then, [x, y]) {
                continue;
            }
            left += 1;
            if !clear(last, [x, y]) {
                trailing.push([x, y]);
            }
        }
    }
    assert!(left > 100, "the plate left {left} pixels");
    assert!(
        trailing.is_empty(),
        "at {render_scale}, the plate trails at {trailing:?}"
    );
    // Each channel's least and most of the plate's color, well inside it, and the clear color.
    let inside = (0..SIZE * SIZE)
        .map(|i| [i % SIZE, i / SIZE])
        .find(|&[x, y]| {
            let at = |dx: i32, dy: i32| [x as i32 + dx, y as i32 + dy];
            (-3..=3).all(|dy| (-3..=3).all(|dx| !clear(&now, at(dx, dy))))
        });
    let plate = pixel_at(
        &now,
        SIZE,
        inside.expect("the plate shows, 7 pixels across"),
    );
    let bounds: [(u8, u8); 4] =
        std::array::from_fn(|c| (plate[c].min(CLEARED[c]), plate[c].max(CLEARED[c])));
    for (i, frame) in antialiased.iter().enumerate() {
        let outside = (frame.as_chunks::<4>().0.iter()).position(|pixel| {
            (pixel.iter().zip(bounds)).any(|(&v, (least, most))| {
                v < least.saturating_sub(2) || v > most.saturating_add(2)
            })
        });
        assert!(
            outside.is_none(),
            "at {render_scale}, frame {}'s pixel {outside:?} is outside the clear color's and the \
             plate's {bounds:?}",
            i + 1
        );
    }
}

/// The antialiasing tests' backdrop: unlit 0.8 in linear light behind the origin, filling the view,
/// drawn by `flat`, `flat_color.slang`.
fn bright_plate(draws: &mut Draws, square: Mesh<[f32; 3]>, flat: Shader<[f32; 3], Vec4>) {
    let behind =
        Mat4::from_translation(Vec3::new(0.0, 0.0, -0.5)) * Mat4::from_scale(Vec3::splat(4.0));
    draws.push(square, flat, behind, Vec4::new(0.8, 0.8, 0.8, 1.0));
}

/// [`bright_plate`], sRGB-encoded, as a frame reads back.
const PLATE: [u8; 4] = [231, 231, 231, 255];

/// Sub-pixel detail from [`seeing_from`], added to `stores`: dark bars aslant across
/// [`bright_plate`].
///
/// The bars are a third of a pixel wide. Each of the 8 offsets draws them over pixels the others
/// don't.
fn thin_bars(stores: &mut Stores) -> Draws {
    thin_bars_of(stores, Vec4::new(0.01, 0.01, 0.01, 1.0))
}

/// [`thin_bars`] of `color`.
fn thin_bars_of(stores: &mut Stores, color: Vec4) -> Draws {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    bright_plate(&mut draws, square, flat);
    // About 19 pixels a unit at the origin.
    for i in 0..5 {
        let bar = Mat4::from_scale_rotation_translation(
            Vec3::new(0.016, 2.6, 1.0),
            Quat::from_rotation_z(0.15 + 0.3 * i as f32),
            Vec3::new(-1.0 + 0.5 * i as f32, 0.0, 0.0),
        );
        draws.push(square, flat, bar, color);
    }
    draws
}

/// [`thin_bars`] still, antialiased: settled, no channel moves more than 2 levels over 16 frames.
///
/// Clipping to the pixels round each pixel moved 24. Those pixels hold the bars only at some
/// offsets.
///
/// Red bars move no more than 3, and show 1.17 times the red of a view of 8 times the pixels each
/// way, averaged down, because the resolve weighs their dimmer light over the plate's. A share of
/// each frame's hue that falls with how far it is from the history's showed 0.93 of it.
pub(crate) fn antialiasing_steadies_what_is_thinner_than_a_pixel() {
    const BY: u32 = 8;
    steadies_what_is_thinner_than_a_pixel(1.0, Vec4::new(0.01, 0.01, 0.01, 1.0), 2);
    let red = Vec4::new(0.8, 0.02, 0.02, 1.0);
    let (seen, size) = steadies_what_is_thinner_than_a_pixel(1.0, red, 3);
    let mut renderer = renderer(size * BY, size * BY);
    let mut stores = Stores::default();
    let draws = thin_bars_of(&mut stores, red);
    let (viewport, viewpoint) = (filling([size * BY; 2]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let truth = averaged_down(&frame_pixels(&mut renderer), size * BY, BY);
    shut_down(renderer);
    let redness = |pixels: &[u8]| -> f32 {
        let pixels = pixels.as_chunks::<4>().0.iter();
        pixels.map(|p| decoded(p[0]) - decoded(p[2])).sum()
    };
    let (seen, truth) = (redness(&seen), redness(&truth));
    assert!(
        seen >= 1.05 * truth,
        "thin red bars show {seen} more red than blue in all, of {truth}"
    );
}

/// [`thin_bars`] still, drawn at half the view's size and upscaled by TAA: settled, no channel
/// moves more than 2 levels over 16 frames. The bars are a sixth of a drawn pixel wide.
pub(crate) fn antialiasing_upscaling_steadies_what_is_thinner_than_a_pixel() {
    steadies_what_is_thinner_than_a_pixel(0.5, Vec4::new(0.01, 0.01, 0.01, 1.0), 2);
}

/// [`antialiasing_steadies_what_is_thinner_than_a_pixel`]'s steadiness, of bars of `color` drawn at
/// `render_scale`: no channel moves more than `most` levels. Returns the last frame and its side.
fn steadies_what_is_thinner_than_a_pixel(
    render_scale: f32,
    color: Vec4,
    most: u8,
) -> (Vec<u8>, u32) {
    const SIZE: u32 = 64;
    const SETTLE: usize = 160;
    const FRAMES: usize = 16;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let draws = thin_bars_of(&mut stores, color);
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut drawn = Vec::new();
    for frame in 0..SETTLE + FRAMES {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            render_scale,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame >= SETTLE {
            drawn.push(frame_pixels(&mut renderer));
        }
    }
    shut_down(renderer);
    // Each channel's range over the frames, and where it's widest.
    let (mut worst, mut at, mut moving) = (0, 0, 0);
    for channel in (0..(SIZE * SIZE * 4) as usize).filter(|channel| channel % 4 != 3) {
        let values = drawn.iter().map(|frame| frame[channel]);
        let range = values.clone().max().unwrap_or(0) - values.min().unwrap_or(0);
        if range > most {
            moving += 1;
        }
        if range > worst {
            (worst, at) = (range, channel / 4);
        }
    }
    let at = [at as u32 % SIZE, at as u32 / SIZE];
    assert!(
        worst <= most,
        "at {render_scale}, a pixel at {at:?} moves {worst} levels over {FRAMES} still frames, and \
         {moving} channels more than {most}"
    );
    (drawn.pop().expect("frames"), SIZE)
}

/// A cut's first frame under TAA resolves without the history of the view before it.
///
/// Eight frames see a sphere and a turned square from the left, then one from the right. Cut to,
/// the last frame matches one after a frame that didn't resolve, which takes no history, at the
/// same offset. So does one jumped to. Not cut to, it blends in the view from the left. Seen from a
/// tool's viewport, which cuts with every move, it keeps the history.
pub(crate) fn antialiasing_forgets_its_history_at_a_cut() {
    const SIZE: u32 = 64;
    const BEFORE: usize = 8;
    let (left, right) = (Vec3::new(-1.5, 0.3, 0.0), Vec3::new(1.5, -0.3, 0.0));
    // The last frame, cut to or not, after a frame without antialiasing or not, from the viewport
    // or not.
    let seen = |cut: bool, jumped: bool, skipped: bool, from_viewport: bool| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let sphere = sphere(&mut stores.meshes, 0.6, 24, 48);
        let material = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
            workflow: metallic(0.0, 0.5),
            ..Material::default()
        });
        let ball =
            MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        let turned = Mat4::from_scale_rotation_translation(
            Vec3::splat(1.3),
            Quat::from_rotation_z(0.35),
            Vec3::new(-0.5, 0.35, 0.0),
        );
        draws.push(square, flat, turned, Vec4::new(0.85, 0.85, 0.95, 1.0));
        draws.push_draw(Mat4::from_translation(Vec3::new(0.45, -0.3, 0.6)), &ball, 0);
        stores.lights = vec![front_light()];
        let viewport = filling([SIZE, SIZE]);
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            seeing_from(left),
            &draws,
        );
        let mut frame = |renderer: &mut Renderer, from, antialiasing, [cut, jumped]: [bool; 2]| {
            let data = RenderData {
                antialiasing,
                cut,
                jumped,
                from_viewport,
                ..stores.data(viewport, seeing_from(from), &draws)
            };
            render_without_ui(renderer, data);
        };
        for _ in 0..BEFORE {
            frame(&mut renderer, left, Antialiasing::Taa, [false; 2]);
        }
        if skipped {
            frame(&mut renderer, left, Antialiasing::None, [false; 2]);
        }
        frame(&mut renderer, right, Antialiasing::Taa, [cut, jumped]);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let without_history = seen(false, false, true, false);
    assert!(
        seen(true, false, false, false) == without_history,
        "the cut's frame resolves against a history"
    );
    assert!(
        seen(false, true, false, false) == without_history,
        "the jump's frame resolves against a history"
    );
    assert!(
        seen(false, false, false, false) != without_history,
        "the frame without a cut takes no history, so the test tests nothing"
    );
    assert!(
        seen(true, false, false, true) == seen(false, false, false, true),
        "the viewport's cut forgets the history"
    );
}

/// A view that stops antialiasing gives back TAA's six RGBA16F images, 48 bytes a pixel.
///
/// The images retire once the GPU is done with their frames, which VMA's count of the engine's
/// allocations shows. The process's usage may not fall, because VMA keeps the blocks.
pub(crate) fn a_view_that_stops_antialiasing_lets_its_history_go() {
    const SIZE: u32 = 512;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    draws.push(
        square,
        flat,
        Mat4::IDENTITY,
        Vec4::new(0.85, 0.85, 0.95, 1.0),
    );
    stores.lights = vec![front_light()];
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frames = |renderer: &mut Renderer, antialiasing, count| {
        for _ in 0..count {
            let data = RenderData {
                antialiasing,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        frame_pixels(renderer);
        renderer.memory_budget().allocated
    };
    let antialiased = frames(&mut renderer, Antialiasing::Taa, 4);
    let after = frames(&mut renderer, Antialiasing::None, 4);
    let history = 6 * 8 * u64::from(SIZE * SIZE);
    assert!(
        antialiased.saturating_sub(after) >= history,
        "allocations went from {antialiased} to {after} bytes, not down by TAA's {history}"
    );
    shut_down(renderer);
}

/// [`thin_bars`] as the view pans and stops: each pixel settles on the offsets' mean gradually.
///
/// Under 1% of pixels land at once from 12 levels off to within 2. The clip's flicker lands 11 by
/// chance. Settling at once jumped 350.
pub(crate) fn antialiasing_settles_without_a_jump_once_the_view_stops() {
    const SIZE: u32 = 64;
    const MOVES: usize = 16;
    const STOPPED: usize = 160;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let draws = thin_bars(&mut stores);
    let viewport = filling([SIZE, SIZE]);
    // Half a pixel a frame at the bars, 4 from the camera, whose view is a quarter turn tall.
    let step = 0.5 * 2.0 * 4.0 * math::libm::tanf(PI / 8.0) / SIZE as f32;
    let at = |frame: usize| {
        let moved = frame.min(MOVES) as f32 - MOVES as f32 / 2.0;
        seeing_from(Vec3::new(step * moved, 0.0, 0.0))
    };
    settle(&mut renderer, &mut stores, viewport, at(0), &draws);
    let mut drawn = Vec::new();
    for frame in 0..=MOVES + STOPPED {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, at(frame), &draws)
        };
        render_without_ui(&mut renderer, data);
        drawn.push(frame_pixels(&mut renderer));
    }
    shut_down(renderer);
    let end = drawn.last().expect("frames");
    // How far each pixel of `frame` is from where it ends: its farthest channel's levels.
    let from_end = |frame: &[u8], at: usize| {
        (0..3)
            .map(|c| frame[at * 4 + c].abs_diff(end[at * 4 + c]))
            .max()
            .unwrap_or(0)
    };
    // How many pixels land in each frame after the view stopped.
    let landed: Vec<usize> = (drawn[MOVES..].windows(2))
        .map(|pair| {
            (0..(SIZE * SIZE) as usize)
                .filter(|&at| from_end(&pair[1], at) <= 2 && from_end(&pair[0], at) >= 12)
                .count()
        })
        .collect();
    let (after, most) = (landed.iter().enumerate())
        .max_by_key(|&(_, count)| *count)
        .map(|(after, count)| (after + 1, *count))
        .expect("frames");
    assert!(
        most <= (SIZE * SIZE / 100) as usize,
        "{most} pixels land at once within 2 levels of where they settle from 12 or more away, \
         {after} frames after the view stops: {landed:?}"
    );
}

/// Still dark squares, antialiased, show their insides as unaliased within a level.
///
/// The squares are a thousandth to a fiftieth in linear light, where an sRGB level spans the least
/// light. Keeping the offsets' draws in thousandths was off by 2.
pub(crate) fn antialiasing_keeps_still_dark_colors_as_drawn() {
    const SIZE: u32 = 64;
    const SETTLE: usize = 64;
    let render = |antialiasing: Antialiasing| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let mut draws = Draws::default();
        // A grid of 4 by 4 squares, each 0.7 across, about 13 pixels.
        for i in 0..16 {
            let at = Vec3::new(
                -1.2 + 0.8 * (i % 4) as f32,
                -1.2 + 0.8 * (i / 4) as f32,
                0.0,
            );
            let placed = Mat4::from_translation(at) * Mat4::from_scale(Vec3::splat(0.7));
            let linear = 0.001 + 0.019 * i as f32 / 15.0;
            draws.push(square, flat, placed, Vec4::new(linear, linear, linear, 1.0));
        }
        let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..SETTLE {
            let data = RenderData {
                antialiasing,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let (antialiased, drawn) = (render(Antialiasing::Taa), render(Antialiasing::None));
    let (mut inside, mut apart) = (0, Vec::new());
    for y in 2..SIZE - 2 {
        for x in 2..SIZE - 2 {
            let at = |dx: i32, dy: i32| [(x as i32 + dx) as u32, (y as i32 + dy) as u32];
            let center = pixel_at(&drawn, SIZE, [x, y]);
            let flat =
                (-2..=2).all(|dy| (-2..=2).all(|dx| pixel_at(&drawn, SIZE, at(dx, dy)) == center));
            if !flat || center == CLEARED {
                continue;
            }
            inside += 1;
            let shown = pixel_at(&antialiased, SIZE, [x, y]);
            if !close(shown, center) {
                apart.push(([x, y], shown, center));
            }
        }
    }
    assert!(
        inside > 1000,
        "{inside} pixels are 2 or more inside a square"
    );
    assert!(
        apart.is_empty(),
        "{} pixels inside a square show otherwise than without antialiasing, as {:?}",
        apart.len(),
        apart.first()
    );
}

/// A dark speck crossing a bright plate, antialiased, leaves no trail 3 pixels past its edge.
///
/// The camera is still, and the speck crosses at 0.25, 1 and 3 pixels a frame. It is drawn with its
/// motion (`moving.slang`) and without (`flat_color.slang`, as a shadow crossing what's still).
pub(crate) fn antialiasing_leaves_no_trail_behind_dark_specks() {
    const SIZE: u32 = 64;
    const STILL: usize = 48;
    // Pixels a unit at the speck's depth, 3.9 from the camera, whose view is a quarter turn tall.
    const PIXELS_A_UNIT: f32 = SIZE as f32 / (2.0 * 3.9 * 0.414_213_57);
    const HALF: f32 = 0.08;
    let dark = Vec4::new(0.01, 0.01, 0.01, 1.0);
    for speed in [0.25, 1.0, 3.0] {
        for returns_motion in [true, false] {
            let mut renderer = renderer(SIZE, SIZE);
            let mut stores = Stores::default();
            let flat = flat_shader(&mut stores.shaders);
            let moving = (stores.shaders)
                .add::<[f32; 3], Vec4>("moving", &shader("moving.slang"), Blend::Opaque)
                .expect("a shader");
            let square = square(&mut stores.meshes);
            let speck = MeshDraw::new(square, moving, dark);
            // The speck's middle in the world, in a frame of its crossing from 0.
            let moves = (40.0 / speed) as usize;
            let middle = |frame: usize| {
                let x = -1.2 + speed * frame as f32 / PIXELS_A_UNIT;
                Vec3::new(x, 0.1, 0.1)
            };
            let placed = |frame| {
                Mat4::from_translation(middle(frame)) * Mat4::from_scale(Vec3::splat(2.0 * HALF))
            };
            let drawing = |stores: &mut Stores, frame| {
                let mut draws = Draws::default();
                bright_plate(&mut draws, square, flat);
                if returns_motion {
                    stores.scene.set(0, placed(frame), &speck, 1);
                    draws.draw_scene();
                } else {
                    draws.push(square, flat, placed(frame), dark);
                }
                draws
            };
            let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
            let draws = drawing(&mut stores, 0);
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            for (i, frame) in (0..STILL).map(|_| 0).chain(0..=moves).enumerate() {
                let draws = drawing(&mut stores, frame);
                let data = RenderData {
                    antialiasing: Antialiasing::Taa,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
                if i < STILL {
                    continue;
                }
                let pixels = frame_pixels(&mut renderer);
                let seen = middle(frame) * PIXELS_A_UNIT;
                let center = [SIZE as f32 / 2.0 + seen.x, SIZE as f32 / 2.0 - seen.y];
                let reach = HALF * PIXELS_A_UNIT + 3.0;
                let trailing: Vec<[u32; 2]> = (0..SIZE * SIZE)
                    .map(|i| [i % SIZE, i / SIZE])
                    .filter(|&[x, y]| {
                        let away = |at: u32, middle: f32| (at as f32 + 0.5 - middle).abs() > reach;
                        let far = away(x, center[0]) || away(y, center[1]);
                        far && !close(pixel_at(&pixels, SIZE, [x, y]), PLATE)
                    })
                    .collect();
                assert!(
                    trailing.is_empty(),
                    "at {speed} pixels a frame, {}, frame {frame} of its crossing: the speck at \
                     {center:?} trails at {trailing:?}, {:?} the first",
                    if returns_motion {
                        "returning its motion"
                    } else {
                        "without its motion"
                    },
                    trailing.first().map(|&at| pixel_at(&pixels, SIZE, at))
                );
            }
            shut_down(renderer);
        }
    }
}

/// Pixels a unit at the origin from [`seeing_from`], in a `size` view.
fn pixels_a_unit(size: u32) -> f32 {
    size as f32 / (2.0 * 4.0 * math::libm::tanf(PI / 8.0))
}

/// A view panning `across` and `down` whole pixels every `over` frames at the origin's depth, so
/// each pixel's point is at a pixel again then.
#[derive(Clone, Copy, Debug)]
struct Pan {
    across: i32,
    down: i32,
    over: usize,
}

impl Pan {
    /// Where frame `frame` sees from, in a view `size` pixels a side.
    fn seeing(self, frame: usize, size: u32) -> Viewpoint {
        let moved = frame as f32 / (self.over as f32 * pixels_a_unit(size));
        seeing_from(Vec3::new(
            -(self.across as f32) * moved,
            self.down as f32 * moved,
            0.0,
        ))
    }
}

/// [`slats_seen`]'s slats, like a slatted table's sides from 9 m.
///
/// The constants are the slats' height, spacing and rise per pixel, then their light, then the
/// plate's. With these, one sample a pixel shows dashes 5 long every 14.
const SLAT_TALL: f32 = 0.36;

const SLATS_APART: f32 = 2.5;

const SLAT_RISE: f32 = 1.0 / 14.0;

const SLAT_LIGHT: f32 = 0.05;

const SLATS_PLATE: f32 = 0.8;

/// A dark speck crossing [`slats_seen`]'s view at `speed` pixels a frame, from 8 in and 2 above the
/// middle, drawn with its motion or without.
#[derive(Clone, Copy, Debug)]
struct Speck {
    speed: f32,
    returns_motion: bool,
}

/// Half a [`Speck`]'s side, in units, 3.9 from the camera: about 3 pixels across at 64 a side.
const SPECK_HALF: f32 = 0.08;

impl Speck {
    /// Where its middle shows, in pixels, in the `kept`th kept frame of a `size` view.
    fn seen(self, kept: usize, size: u32) -> [f32; 2] {
        [8.0 + self.speed * kept as f32, size as f32 / 2.0 - 2.0]
    }
}

/// A dark foreground square crossing [`slats_seen_with`]'s slats.
#[derive(Clone, Copy, Debug)]
struct CrossingSpeck {
    start_x: f32,
    y: f32,
    z: f32,
    half: f32,
    speed: f32,
    returns_motion: bool,
}

impl CrossingSpeck {
    /// Where its middle shows, in pixels, in the `kept`th kept frame.
    fn seen(self, kept: usize) -> [f32; 2] {
        [self.start_x + self.speed * kept as f32, self.y]
    }
}

/// Frames `frames` of a `size` view, antialiased, panning by `pan` past sub-pixel slats of
/// `slat_color` right before a plate of `plate_color`, with `speck` crossing them.
fn slats_seen_with(
    size: u32,
    pan: Pan,
    frames: std::ops::Range<usize>,
    speck: Option<CrossingSpeck>,
    slat_color: Vec3,
    plate_color: Vec3,
) -> Vec<Vec<u8>> {
    let mut renderer = renderer(size, size);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let moving = (stores.shaders)
        .add::<[f32; 3], Vec4>("moving", &shader("moving.slang"), Blend::Opaque)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let black = Vec4::new(0.01, 0.01, 0.01, 1.0);
    let speck_draw = MeshDraw::new(square, moving, black);
    let unit = pixels_a_unit(size);
    let apart = SLATS_APART / unit;
    let half = size as f32 / (2.0 * unit);
    let start = frames.start;
    let drawing = |stores: &mut Stores, frame: usize| {
        let camera = pan.seeing(frame, size).position.as_vec3();
        let mut draws = Draws::default();
        // Right behind the slats, so the two move alike.
        let behind = Mat4::from_translation(Vec3::new(0.0, 0.0, -0.01))
            * Mat4::from_scale(Vec3::splat(800.0));
        draws.push(square, flat, behind, plate_color.extend(1.0));
        // The slats across the view, each fixed in the world.
        let middle = ((camera.y - camera.x * SLAT_RISE) / apart).round() as i32;
        let rows = ((half * (1.0 + SLAT_RISE) + 0.2) / apart).ceil() as i32;
        for row in middle - rows..=middle + rows {
            let slat = Mat4::from_scale_rotation_translation(
                Vec3::new(800.0, SLAT_TALL / unit, 1.0),
                Quat::from_rotation_z(math::libm::atanf(SLAT_RISE)),
                Vec3::new(0.0, row as f32 * apart, 0.0),
            );
            draws.push(square, flat, slat, slat_color.extend(1.0));
        }
        if let Some(speck) = speck {
            let nearer = size as f32 / (2.0 * (4.0 - speck.z) * math::libm::tanf(PI / 8.0));
            let seen = speck.seen(frame.saturating_sub(start));
            let at = Vec3::new(
                camera.x + (seen[0] - size as f32 / 2.0) / nearer,
                camera.y - (seen[1] - size as f32 / 2.0) / nearer,
                speck.z,
            );
            let placed =
                Mat4::from_translation(at) * Mat4::from_scale(Vec3::splat(2.0 * speck.half));
            if speck.returns_motion {
                stores.scene.set(0, placed, &speck_draw, 1);
                draws.draw_scene();
            } else {
                draws.push(square, flat, placed, black);
            }
        }
        draws
    };
    let viewport = filling([size, size]);
    let draws = drawing(&mut stores, 0);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        pan.seeing(0, size),
        &draws,
    );
    let mut drawn = Vec::new();
    for frame in 0..frames.end {
        let draws = drawing(&mut stores, frame);
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, pan.seeing(frame, size), &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame >= start {
            drawn.push(frame_pixels(&mut renderer));
        }
    }
    shut_down(renderer);
    drawn
}

/// Frames `frames` of a `size` view, antialiased, panning by `pan` past dark sub-pixel slats right
/// before a bright plate, with `speck` crossing them.
fn slats_seen(
    size: u32,
    pan: Pan,
    frames: std::ops::Range<usize>,
    speck: Option<Speck>,
) -> Vec<Vec<u8>> {
    let speck = speck.map(|speck| CrossingSpeck {
        start_x: 8.0,
        y: size as f32 / 2.0 - 2.0,
        z: 0.1,
        half: SPECK_HALF,
        speed: speck.speed,
        returns_motion: speck.returns_motion,
    });
    slats_seen_with(
        size,
        pan,
        frames,
        speck,
        Vec3::splat(SLAT_LIGHT),
        Vec3::splat(SLATS_PLATE),
    )
}

/// Frames a point must have shown for the panning tests to measure it, as one come into view since
/// has a history as young.
const AGED: usize = 48;

/// Whether (`x`, `y`) of a view panning by `pan` has shown for [`AGED`] frames, 2 or more pixels
/// inside a `size` view.
fn aged(pan: Pan, size: u32, [x, y]: [i32; 2]) -> bool {
    let old = |at: i32, moves: i32| at * pan.over as i32 >= AGED as i32 * moves;
    let inside = 2..size as i32 - 2;
    inside.contains(&x) && inside.contains(&y) && old(x, pan.across) && old(y, pan.down)
}

/// How points change as the view pans.
///
/// It takes `samples` of `frames` `pan.over` apart, and compares each [`aged`] pixel of the first
/// with where its point shows later. Returns the points, those whose most-changing channel ranges
/// over 8 levels, and the mean range.
fn wander(frames: &[Vec<u8>], size: u32, pan: Pan, samples: usize) -> (usize, usize, f32) {
    let seen = |x: i32, y: i32, i: usize| [x + i as i32 * pan.across, y + i as i32 * pan.down];
    let (mut points, mut over, mut sum) = (0, 0, 0.0);
    for y in 0..size as i32 {
        for x in 0..size as i32 {
            if !aged(pan, size, [x, y]) || !aged(pan, size, seen(x, y, samples - 1)) {
                continue;
            }
            let range = (0..3)
                .map(|channel| {
                    let values = (0..samples).map(|i| {
                        let at = seen(x, y, i).map(|v| v as u32);
                        pixel_at(&frames[i * pan.over], size, at)[channel]
                    });
                    values.clone().max().unwrap_or(0) - values.min().unwrap_or(0)
                })
                .max()
                .unwrap_or(0);
            points += 1;
            over += usize::from(range > 8);
            sum += f32::from(range);
        }
    }
    (points, over, sum / points as f32)
}

/// [`slats_seen`] panning by two [`Pan`]s: [`aged`] points hold.
///
/// - The mean range is under 5 levels, and under 1 in 20 points range over 8.
/// - The frame is at least the slats' cover darker than the plate (1.5 times still, as the resolve
///   weighs by luminance).
///
/// Clipping only to neighbors gave mean ranges of 8.4 and 12, 46% and 63% over 8, and 0.19 and
/// 0.36 of that darkness.
pub(crate) fn antialiasing_steadies_what_is_thinner_than_a_pixel_as_the_view_moves() {
    const WARM: usize = 96;
    let pans = [
        (
            Pan {
                across: 1,
                down: 1,
                over: 3,
            },
            96,
            8,
        ),
        (
            Pan {
                across: 9,
                down: 3,
                over: 7,
            },
            128,
            4,
        ),
    ];
    for (pan, size, samples) in pans {
        let frames = slats_seen(size, pan, WARM..WARM + samples * pan.over, None);
        let (points, over, mean) = wander(&frames, size, pan, samples);
        assert!(points > 3000, "{pan:?}: {points} points");
        assert!(
            over * 20 <= points && mean <= 5.0,
            "{pan:?}: of {points} points {over} range over more than 8 levels, and their mean \
             range is {mean}"
        );
        // The mean light of the last frame's aged pixels, below the plate's.
        let last = frames.last().expect("frames");
        let lights: Vec<f32> = (0..size * size)
            .map(|i| [i % size, i / size])
            .filter(|at| aged(pan, size, at.map(|v| v as i32)))
            .map(|at| decoded(pixel_at(last, size, at)[1]))
            .collect();
        let darker = SLATS_PLATE - lights.iter().sum::<f32>() / lights.len() as f32;
        // What the slats cover of the plate, as much darker as they are.
        let cover = SLAT_TALL * math::libm::sqrtf(1.0 + SLAT_RISE * SLAT_RISE) / SLATS_APART;
        let covered = cover * (SLATS_PLATE - SLAT_LIGHT);
        assert!(
            darker >= covered,
            "{pan:?}: the frame is {darker} darker than the plate, and the slats cover {covered}"
        );
    }
}

/// A [`Speck`] crossing [`slats_seen`]'s flickering slats leaves no trail.
///
/// Under 10 pixels a frame, 3 past its edge, show over 2 levels darker. That holds because a change
/// ends the flicker evidence. Keeping the evidence left 100. With its motion, the speck's middle is
/// at most 90. Without its motion, the middle is 102 and 193.
pub(crate) fn antialiasing_leaves_no_trail_behind_what_crosses_flickering_pixels() {
    const SIZE: u32 = 64;
    const WARM: usize = 64;
    let pan = Pan {
        across: 1,
        down: 1,
        over: 3,
    };
    // Pixels a unit at the speck's depth, 3.9 from the camera.
    let unit = SIZE as f32 / (2.0 * 3.9 * math::libm::tanf(PI / 8.0));
    let reach = SPECK_HALF * unit + 3.0;
    for speed in [0.25, 1.0] {
        let frames = WARM..WARM + (40.0 / speed) as usize;
        let without = slats_seen(SIZE, pan, frames.clone(), None);
        for returns_motion in [true, false] {
            let speck = Speck {
                speed,
                returns_motion,
            };
            let with = slats_seen(SIZE, pan, frames.clone(), Some(speck));
            let (mut darker, mut faintest) = (0, 0);
            for (kept, (with, without)) in with.iter().zip(&without).enumerate() {
                let center = speck.seen(kept, SIZE);
                let away = |at: u32, middle: f32| (at as f32 + 0.5 - middle).abs() > reach;
                darker += (0..SIZE * SIZE)
                    .map(|i| [i % SIZE, i / SIZE])
                    .filter(|&[x, y]| away(x, center[0]) || away(y, center[1]))
                    .filter(|&at| {
                        let shown = pixel_at(with, SIZE, at)[1];
                        shown.saturating_add(2) < pixel_at(without, SIZE, at)[1]
                    })
                    .count();
                let middle = pixel_at(with, SIZE, center.map(|v| v as u32));
                faintest = faintest.max(middle[1]);
            }
            let how = if returns_motion {
                "returning its motion"
            } else {
                "without its motion"
            };
            assert!(
                darker <= 10 * with.len(),
                "at {speed} pixels a frame, {how}: {darker} pixels over {} frames show darker \
                 behind the speck than without it",
                with.len()
            );
            // The speck's 0.01, sRGB-encoded, is 25.
            assert!(
                !returns_motion || faintest <= 90,
                "at {speed} pixels a frame, {how}: the speck's middle shows as bright as {faintest}"
            );
        }
    }
}

/// Panning thin saturated colored slats hold steady chroma under TAA without desaturating.
///
/// Symmetric gamut-clamped `Co`/`Cg` widening keeps both `R - B` and `G - (R + B) / 2` steady
/// across miss frames while preserving the slats' mean chromaticity over a contrasting dark plate.
pub fn antialiasing_steadies_colored_thin_slats_without_hue_flicker() {
    const SIZE: u32 = 96;
    const WARM: usize = 96;
    const SAMPLES: usize = 8;
    let pan = Pan {
        across: 1,
        down: 1,
        over: 3,
    };
    let plate = Vec3::splat(0.04);
    let cover = SLAT_TALL * math::libm::sqrtf(1.0 + SLAT_RISE * SLAT_RISE) / SLATS_APART;
    let cases = [
        ("red", Vec3::new(0.85, 0.02, 0.02), true),
        ("green", Vec3::new(0.02, 0.85, 0.02), false),
    ];
    for (name, slat, is_red) in cases {
        let frames = slats_seen_with(
            SIZE,
            pan,
            WARM..WARM + SAMPLES * pan.over,
            None,
            slat,
            plate,
        );
        let seen = |x: i32, y: i32, i: usize| [x + i as i32 * pan.across, y + i as i32 * pan.down];
        let (mut points, mut over_chroma, mut sum_rb, mut sum_grb) =
            (0usize, 0usize, 0.0f32, 0.0f32);
        for y in 0..SIZE as i32 {
            for x in 0..SIZE as i32 {
                if !aged(pan, SIZE, [x, y]) || !aged(pan, SIZE, seen(x, y, SAMPLES - 1)) {
                    continue;
                }
                let (mut rb_min, mut rb_max) = (f32::INFINITY, f32::NEG_INFINITY);
                let (mut grb_min, mut grb_max) = (f32::INFINITY, f32::NEG_INFINITY);
                for i in 0..SAMPLES {
                    let at = seen(x, y, i).map(|v| v as u32);
                    let p = pixel_at(&frames[i * pan.over], SIZE, at);
                    let (r, g, b) = (f32::from(p[0]), f32::from(p[1]), f32::from(p[2]));
                    let rb = r - b;
                    let grb = g - 0.5 * (r + b);
                    rb_min = rb_min.min(rb);
                    rb_max = rb_max.max(rb);
                    grb_min = grb_min.min(grb);
                    grb_max = grb_max.max(grb);
                }
                let rb_range = rb_max - rb_min;
                let grb_range = grb_max - grb_min;
                points += 1;
                over_chroma += usize::from(rb_range > 10.0 || grb_range > 10.0);
                sum_rb += rb_range;
                sum_grb += grb_range;
            }
        }
        assert!(points > 3000, "{name} slats: only {points} aged points");
        let mean_rb_range = sum_rb / points as f32;
        let mean_grb_range = sum_grb / points as f32;
        assert!(
            mean_rb_range <= 6.0 && mean_grb_range <= 6.0 && over_chroma * 20 <= points,
            "{name} slats: chroma wandered mean R-B={mean_rb_range:.2}, \
             G-(R+B)/2={mean_grb_range:.2}, {over_chroma}/{points} points > 10 levels"
        );

        let last = frames.last().expect("frames");
        let (mut lin_rb_sum, mut lin_grb_sum, mut aged_count) = (0.0f32, 0.0f32, 0usize);
        for y in 0..SIZE {
            for x in 0..SIZE {
                if !aged(pan, SIZE, [x as i32, y as i32]) {
                    continue;
                }
                let p = pixel_at(last, SIZE, [x, y]);
                let (r, g, b) = (decoded(p[0]), decoded(p[1]), decoded(p[2]));
                lin_rb_sum += r - b;
                lin_grb_sum += g - 0.5 * (r + b);
                aged_count += 1;
            }
        }
        let mean_lin_rb = lin_rb_sum / aged_count as f32;
        let mean_lin_grb = lin_grb_sum / aged_count as f32;
        let expected_chroma = cover * (0.85 - 0.02);
        if is_red {
            assert!(
                mean_lin_rb >= 0.55 * expected_chroma && mean_lin_grb <= -0.25 * expected_chroma,
                "red slats desaturated: mean linear R-B={mean_lin_rb:.4}, \
                 G-(R+B)/2={mean_lin_grb:.4} (expected chroma ~{expected_chroma:.4})"
            );
        } else {
            assert!(
                mean_lin_grb >= 0.55 * expected_chroma && mean_lin_rb.abs() <= 0.02,
                "green slats desaturated or hue-shifted: mean linear G-(R+B)/2={mean_lin_grb:.4}, \
                 R-B={mean_lin_rb:.4} (expected chroma ~{expected_chroma:.4})"
            );
        }
    }
}

/// Newly uncovered panning thin slats settle quickly behind a crossing foreground speck.
///
/// Same-surface neighbor priming and consensus boost rebuild flicker evidence within a few
/// frames after disocclusion while keeping the foreground speck dark and ghost-free.
pub fn antialiasing_clears_flicker_wake_quickly_behind_crossing_speck() {
    const SIZE: u32 = 96;
    const WARM: usize = 80;
    const CROSS: usize = 64;
    const SPECK_Z: f32 = 0.6;
    const HALF_PX: f32 = 2.5;
    const START_X: f32 = 14.0;
    const SPECK_Y: f32 = 38.0;
    let pan = Pan {
        across: 1,
        down: 1,
        over: 3,
    };
    let nearer = SIZE as f32 / (2.0 * (4.0 - SPECK_Z) * math::libm::tanf(PI / 8.0));
    let speck = CrossingSpeck {
        start_x: START_X,
        y: SPECK_Y,
        z: SPECK_Z,
        half: HALF_PX / nearer,
        speed: 1.0,
        returns_motion: true,
    };
    let frames = WARM..WARM + CROSS;
    let without = slats_seen_with(
        SIZE,
        pan,
        frames.clone(),
        None,
        Vec3::splat(SLAT_LIGHT),
        Vec3::splat(SLATS_PLATE),
    );
    let with = slats_seen_with(
        SIZE,
        pan,
        frames,
        Some(speck),
        Vec3::splat(SLAT_LIGHT),
        Vec3::splat(SLATS_PLATE),
    );

    let reach = HALF_PX + 3.0;
    let (mut darker, mut faintest) = (0usize, 0u8);
    for (kept, (with_frame, without_frame)) in with.iter().zip(&without).enumerate() {
        let center = speck.seen(kept);
        let away = |at: u32, middle: f32| (at as f32 + 0.5 - middle).abs() > reach;
        darker += (0..SIZE * SIZE)
            .map(|i| [i % SIZE, i / SIZE])
            .filter(|&[x, y]| away(x, center[0]) || away(y, center[1]))
            .filter(|&at| {
                let shown = pixel_at(with_frame, SIZE, at)[1];
                shown.saturating_add(4) < pixel_at(without_frame, SIZE, at)[1]
            })
            .count();
        let middle = pixel_at(with_frame, SIZE, center.map(|v| v as u32));
        faintest = faintest.max(middle[1]);
    }
    assert!(
        faintest <= 75,
        "foreground speck lost contrast: brightest center green was {faintest}"
    );
    assert!(
        darker <= 10 * with.len(),
        "foreground speck left a dark trail: {darker} pixels over {} frames",
        with.len()
    );

    let (mut wake_points, mut wake_over, mut wake_range_sum) = (0usize, 0usize, 0.0f32);
    let (mut base_range_sum, mut base_over) = (0.0f32, 0usize);
    let (mut wake_diff_sum, mut wake_diff_count) = (0.0f32, 0usize);
    for k in 10..=35 {
        let x_u = 10 + k as i32;
        for y_u in 37..=38i32 {
            let covered_g = pixel_at(&with[k - 3], SIZE, [x_u as u32, y_u as u32])[1];
            let baseline_g = pixel_at(&without[k - 3], SIZE, [x_u as u32, y_u as u32])[1];
            assert!(
                covered_g < 75 && baseline_g > 150,
                "expected wake pixel ({x_u}, {y_u}) at frame {k} to be covered 3 frames earlier \
                 (with={covered_g}, without={baseline_g})"
            );
            let (mut lo, mut hi) = (u8::MAX, 0u8);
            let (mut b_lo, mut b_hi) = (u8::MAX, 0u8);
            for step in 4..=8 {
                let f = k + step * pan.over;
                let at = [
                    (x_u + step as i32 * pan.across) as u32,
                    (y_u + step as i32 * pan.down) as u32,
                ];
                let g_with = pixel_at(&with[f], SIZE, at)[1];
                let g_without = pixel_at(&without[f], SIZE, at)[1];
                lo = lo.min(g_with);
                hi = hi.max(g_with);
                b_lo = b_lo.min(g_without);
                b_hi = b_hi.max(g_without);
                if step >= 6 {
                    wake_diff_sum += f32::from(g_with.abs_diff(g_without));
                    wake_diff_count += 1;
                }
            }
            let range = hi - lo;
            let b_range = b_hi - b_lo;
            wake_points += 1;
            wake_over += usize::from(range > 10);
            base_over += usize::from(b_range > 10);
            wake_range_sum += f32::from(range);
            base_range_sum += f32::from(b_range);
        }
    }
    let wake_mean_range = wake_range_sum / wake_points as f32;
    let base_mean_range = base_range_sum / wake_points as f32;
    let wake_mean_diff = wake_diff_sum / wake_diff_count as f32;
    assert!(
        base_mean_range <= 1.8 && base_over == 0,
        "steady panning slats wandered too much: mean range {base_mean_range:.2}, \
         {base_over}/{wake_points} points > 10 levels"
    );
    assert!(
        wake_mean_range <= 7.5 && wake_over * 5 <= wake_points,
        "flicker wake stayed unsteady 12..24 frames after uncover: mean range \
         {wake_mean_range:.2} (baseline {base_mean_range:.2}), {wake_over}/{wake_points} \
         (baseline {base_over}/{wake_points}) points > 10 levels"
    );
    assert!(
        wake_mean_diff <= 15.0,
        "flicker wake diverged from uncrossed slats 18..24 frames after uncover: mean green diff \
         {wake_mean_diff:.2} levels"
    );
}

/// A 4-pixel square blinking every 5 frames over a plate in a still view leaves no ghost.
///
/// Each last frame off shows the plate within a level, at the view's size and drawn at 0.75 of it.
///
/// - A bright square over a dark plate: its edge looks like flicker. But the edge stood still and
///   changed at an offset, which offsets alone don't do. Taking the edge for flicker kept 135.
/// - A blue square over a red plate, and a magenta one over a green plate, as bright by YCoCg's
///   luminance: only the hue changes. Judged by that luminance alone, the red plate stayed purple.
pub(crate) fn antialiasing_keeps_no_ghost_of_what_blinks_in_a_still_view() {
    const SIZE: u32 = 64;
    const SHOWS: usize = 5;
    let gray = |light: f32| Vec4::new(light, light, light, 1.0);
    let (red, blue) = (Vec4::new(0.8, 0.0, 0.0, 1.0), Vec4::new(0.0, 0.0, 0.8, 1.0));
    let (green, magenta) = (Vec4::new(0.0, 0.8, 0.0, 1.0), Vec4::new(0.8, 0.0, 0.8, 1.0));
    for (plate, blinking, render_scale) in [
        (gray(0.05), gray(0.8), 1.0),
        (green, magenta, 1.0),
        (red, blue, 0.75),
    ] {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let drawing = |frame: usize| {
            let mut draws = Draws::default();
            let behind = Mat4::from_translation(Vec3::new(0.0, 0.0, -0.01))
                * Mat4::from_scale(Vec3::splat(8.0));
            draws.push(square, flat, behind, plate);
            if (frame / SHOWS).is_multiple_of(2) {
                let lit = Mat4::from_scale(Vec3::splat(4.0 / pixels_a_unit(SIZE)));
                draws.push(square, flat, lit, blinking);
            }
            draws
        };
        let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
        let draws = drawing(0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let shown = plate.to_array().map(encoded);
        for frame in 0..160 {
            let draws = drawing(frame);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                render_scale,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            if frame < 100 || frame % (2 * SHOWS) != 2 * SHOWS - 1 {
                continue;
            }
            let pixels = frame_pixels(&mut renderer);
            let middle = region(&pixels, SIZE, [SIZE / 2 - 1, SIZE / 2 - 1], [3, 3]);
            let off = (middle.as_chunks::<4>().0.iter())
                .flat_map(|pixel| (0..3).map(|i| pixel[i].abs_diff(shown[i])))
                .max();
            assert!(
                off <= Some(1),
                "at {render_scale}, frame {frame}, the last of 5 without the {blinking} square, is \
                 {off:?} levels off the {plate} plate where its middle was"
            );
        }
        shut_down(renderer);
    }
}

/// [`edges_seen`] drawn at half the view's size and upscaled by TAA, against its reference of
/// frames 1, 2, 4 and 16.
///
/// By the 16th frame, the view is nearer the 4-times view averaged down than its first frame, and
/// than the view drawn at half its size without antialiasing, which the spatial filter upscales.
/// The canvas draws at the view's own pixels, as without antialiasing.
pub(crate) fn antialiasing_upscales_edges_frame_by_frame() {
    const SIZE: u32 = EDGES_SIZE;
    const LARGER: u32 = 4;
    const SHOWN: [usize; 4] = [1, 2, 4, 16];
    let antialiased = edges_seen_at(1, 0.5, Antialiasing::Taa, 16);
    let shown = SHOWN.map(|frame| antialiased[frame - 1].as_slice());
    compare(
        "antialiased_upscaled",
        SIZE * SHOWN.len() as u32,
        SIZE,
        &side_by_side_of(&shown, SIZE, SIZE),
    );
    let spatial = edges_seen_at(1, 0.5, Antialiasing::None, 1).remove(0);
    let aliased = edges_seen(1, Antialiasing::None, 1).remove(0);
    let larger = edges_seen(LARGER, Antialiasing::None, 1).remove(0);
    let truth = averaged_down(&larger, SIZE * LARGER, LARGER);
    let last = &antialiased[15];
    let [resolved, first, upscaled] =
        [last, &antialiased[0], &spatial].map(|frame| linear_distance(frame, &truth));
    assert!(
        resolved < 0.8 * upscaled && resolved < 0.8 * first,
        "the 16th frame is {resolved} from the view averaged down, its first {first}, and the view \
         upscaled without antialiasing {upscaled}"
    );
    let canvas = |frame: &[u8]| region(frame, SIZE, [8, SIZE - 20], [12, 12]);
    assert!(
        canvas(last) == canvas(&aliased),
        "the canvas shows as it does without antialiasing"
    );
}

/// TAA drawing at half the view's size keeps its six RGBA16F images at the view's size, 48 bytes
/// a shown pixel. A view that stops antialiasing gives back that much, four times what images of
/// the drawn size would hold.
pub(crate) fn antialiasing_upscaling_keeps_its_history_at_the_views_size() {
    const SIZE: u32 = 512;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let (draws, _) = settled_square(&mut renderer, &mut stores, SIZE);
    let viewport = filling([SIZE, SIZE]);
    let mut frames = |renderer: &mut Renderer, antialiasing, count| {
        for _ in 0..count {
            let data = RenderData {
                antialiasing,
                render_scale: 0.5,
                ..stores.data(viewport, Viewpoint::default(), &draws)
            };
            render_without_ui(renderer, data);
        }
        frame_pixels(renderer);
        renderer.memory_budget().allocated
    };
    let antialiased = frames(&mut renderer, Antialiasing::Taa, 4);
    let after = frames(&mut renderer, Antialiasing::None, 4);
    let history = 6 * 8 * u64::from(SIZE * SIZE);
    assert!(
        antialiased.saturating_sub(after) >= history,
        "allocations went from {antialiased} to {after} bytes, not down by TAA's {history}"
    );
    shut_down(renderer);
}

/// TAA drawing at half the view's size makes no upscaled colors: its resolve writes the view's
/// size. For what reads them, the IDs are upscaled to the view's size. Without antialiasing, the
/// colors are upscaled too.
pub(crate) fn antialiasing_upscaling_makes_no_upscaled_colors() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let (draws, _) = settled_square(&mut renderer, &mut stores, SIZE);
    let viewport = filling([SIZE, SIZE]);
    let mut listed = |antialiasing| {
        let data = RenderData {
            antialiasing,
            render_scale: 0.5,
            list_images: true,
            ..stores.data(viewport, Viewpoint::default(), &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer);
        let size_of = |name: &str| {
            (renderer.images().iter())
                .find(|image| image.name == name)
                .map(|image| image.size)
        };
        (size_of("view upscaled"), size_of("view ids upscaled"))
    };
    for _ in 0..2 {
        let (colors, ids) = listed(Antialiasing::Taa);
        assert_eq!(colors, None, "TAA upscaling makes upscaled colors");
        assert_eq!(ids, Some([SIZE; 2]), "TAA upscaling's IDs");
    }
    let (colors, ids) = listed(Antialiasing::None);
    assert_eq!(colors, Some([SIZE; 2]), "the spatial upscale's colors");
    assert_eq!(ids, Some([SIZE; 2]), "the spatial upscale's IDs");
    shut_down(renderer);
}

/// A view whose frames take the GPU longer than they may is drawn at two thirds of its scale, and what
/// it holds over frames goes on. No square of pixels changes half as much as where the scale is set
/// anew, which starts the reflections', the occlusion's and TAA's histories over. So it is from the
/// view's own size too, where TAA takes more offsets as it's drawn smaller. The view is back at its
/// scale once its frames have time.
pub(crate) fn a_view_drawn_smaller_to_keep_to_its_time_keeps_its_history() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let viewport = filling([WIDTH, HEIGHT]);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    // The size a frame draws at, and the mean light of each 7 by 7 pixels.
    let mut frame = |render_scale, frame_time| {
        let data = RenderData {
            reflections: Some(Reflections::default()),
            ambient_occlusion: Some(AmbientOcclusion::default()),
            antialiasing: Antialiasing::Taa,
            render_scale,
            frame_time,
            list_images: true,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        let depth = renderer
            .images()
            .iter()
            .find(|image| image.name == "view depth");
        let squares = (0..HEIGHT / 8).flat_map(|y| (0..WIDTH / 8).map(move |x| [x, y]));
        let light: Vec<Vec3> = squares
            .map(|at| linear_mean(&pixels, WIDTH, at.map(|side| 8 * side + 4), 3))
            .collect();
        (depth.expect("the view's depth").size, light)
    };
    let short = Some(Duration::from_nanos(1));
    // How far a square changes from a frame to the next at most, from `scale` to two thirds of it.
    let mut changes = |scale: f32, render_scale, frame_time| {
        for _ in 0..32 {
            frame(scale, None);
        }
        let (mut size, mut last) = frame(scale, None);
        let sized = |scale: f32| [WIDTH, HEIGHT].map(|side| (side as f32 * scale).round() as u32);
        assert_eq!(size, sized(scale));
        let mut most = 0.0_f32;
        for _ in 0..24 {
            let (drawn, light) = frame(render_scale, frame_time);
            let moved = (light.iter().zip(&last)).map(|(now, then)| (now - then).abs());
            most = moved.fold(most, |most, moved| most.max(moved.max_element()));
            (size, last) = (drawn, light);
        }
        assert_eq!(size, sized(scale / 1.5));
        most
    };
    let anew = changes(0.75, 0.5, None);
    for scale in [1.0, 0.75] {
        let held = changes(scale, scale, short);
        assert!(
            held < 0.5 * anew,
            "from {scale}, a square changes by {held} as the view is drawn smaller, and by {anew} as \
             it starts over"
        );
    }
    // The view is still drawn at two thirds of 0.75. Then its frames may take as long as they do.
    assert_eq!(frame(0.75, short).0, [48, 32]);
    for _ in 0..70 {
        frame(0.75, Some(Duration::from_secs(1)));
    }
    assert_eq!(frame(0.75, Some(Duration::from_secs(1))).0, [72, 48]);
    shut_down(renderer);
}

/// Reflections in [`reflection_scene`], drawn at half the view's size and upscaled by TAA, mirror
/// the red sphere as at the view's own size.
///
/// The kept colors sample the whole of TAA's view at the view's size. Read at the drawn pixels'
/// coordinates, they would hold its top left quarter, and the floor would mirror the sky. Round
/// the sphere's mirror, the mean linear-light difference from the view at its own size is under
/// 0.03, where the mirror without reflections is more than 0.1 off.
pub(crate) fn reflections_mirror_the_whole_view_under_antialiasing_upscaling() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let mut reflecting = |reflections, render_scale| {
        for _ in 0..16 {
            let data = RenderData {
                reflections,
                antialiasing: Antialiasing::Taa,
                render_scale,
                ..stores.data(viewport, viewpoint, draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let on = Some(Reflections::default());
    let (full, half, without) = (
        reflecting(on, 1.0),
        reflecting(on, 0.5),
        reflecting(None, 1.0),
    );
    shut_down(renderer);
    let mirrored = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.mirrored);
    let [r, g, b, _] = pixel_at(&half, WIDTH, mirrored).map(i32::from);
    assert!(
        r > g + 40 && r > b + 40,
        "upscaled, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let round = |frame: &[u8]| region(frame, WIDTH, [mirrored[0] - 8, mirrored[1] - 6], [16, 12]);
    let (apart, effect) = (
        linear_distance(&round(&half), &round(&full)),
        linear_distance(&round(&without), &round(&full)),
    );
    assert!(
        apart < 0.03 && effect > 0.1,
        "round the mirrored sphere, the upscaled view is {apart} from the view at its own size, \
         which is {effect} from the view without reflections"
    );
}

/// Depth of field on [`focus_scene`], drawn at half the view's size and upscaled by TAA, blurs as
/// at the view's own size.
///
/// - The square in focus, at the view's middle, keeps its right and bottom edges as sharp as
///   without depth of field, within 4 levels. Depth read at the shown pixels' coordinates would be
///   past the drawn depth there, as far as depth goes, and blur them.
/// - Over the view, the mean linear-light difference from the view at its own size is under a
///   fifth of what depth of field changes there. Circles in drawn pixels would blur half as far.
pub(crate) fn depth_of_field_blurs_alike_under_antialiasing_upscaling() {
    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 360;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = focus_scene(&mut stores);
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
    let mut frames = |depth_of_field, render_scale| {
        for _ in 0..24 {
            let data = RenderData {
                depth_of_field,
                antialiasing: Antialiasing::Taa,
                render_scale,
                ..stores.data(viewport, viewpoint, &scene.draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let (full, half) = (frames(Some(focus), 1.0), frames(Some(focus), 0.5));
    let (sharp, half_sharp) = (frames(None, 1.0), frames(None, 0.5));
    shut_down(renderer);
    // Within 8 pixels of the focused square's right and bottom edges, over the stripes far behind.
    let [gx, gy] = pixel_of(viewpoint, size, scene.focused);
    let right = (gx + 54..gx + 61).map(|x| [x, gy + 30]);
    for [x, y] in right.chain((gy + 54..gy + 61).map(|y| [gx + 30, y])) {
        let (got, want) = (
            pixel_at(&half, WIDTH, [x, y]),
            pixel_at(&half_sharp, WIDTH, [x, y]),
        );
        let off = (got.iter().zip(want)).map(|(&a, b)| a.abs_diff(b)).max();
        assert!(
            off <= Some(4),
            "upscaled, the square in focus's edge at ({x}, {y}) is {got:?}, not {want:?}"
        );
    }
    let (apart, effect) = (
        linear_distance(&half, &full),
        linear_distance(&sharp, &full),
    );
    assert!(
        apart < effect / 5.0,
        "upscaled, the view is {apart} from the view at its own size, which depth of field moves \
         {effect}"
    );
}

/// Motion blur, drawn at half the view's size and upscaled by TAA, smears as at the view's own
/// size.
///
/// - A plate moving right of the view's middle blurs at its side edges: a pixel past each, over 40
///   rows, differs from the plate unblurred by more than 0.02 on average in linear light: 0.03 and
///   0.1, about half what the view at its own size differs, whose unblurred edge is sharper. Depth
///   and motion read at the shown pixels' coordinates would be past the drawn ones there, and the
///   plate wouldn't blur.
/// - As the camera turns, stripes away from the plate are within a third of their blur from the
///   view blurred at its own size. Velocities in drawn pixels would blur them half as far.
pub(crate) fn motion_blur_smears_alike_under_antialiasing_upscaling() {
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
    // The last of 8 frames: the plate moving right to 0.45 right of the middle, or still there as
    // the camera turns 4 degrees a frame.
    let mut render = |motion_blur, render_scale, turning: bool| {
        for frame in 0..8 {
            let frame = frame as f32;
            let x = if turning { 0.45 } else { 0.3 * frame - 1.65 };
            stores.scene.set(0, at(x), &draw, 1);
            let turn = if turning { 4.0 * frame - 14.0 } else { 0.0 };
            let data = RenderData {
                motion_blur,
                antialiasing: Antialiasing::Taa,
                render_scale,
                ..stores.data(viewport, seen(turn), &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let blur = Some(MotionBlur { shutter: 0.5 });
    let (moved, moved_sharp) = (render(blur, 0.5, false), render(None, 0.5, false));
    let (full, full_sharp) = (render(blur, 1.0, true), render(None, 1.0, true));
    let half = render(blur, 0.5, true);
    shut_down(renderer);
    let [px, py] = pixel_of(seen(0.0), size, Vec3::new(0.45, 0.0, -4.0));
    let apart = |a: &[u8], b: &[u8], x: u32| {
        let rows = py - 20..py + 20;
        let sum: f32 = (rows.clone())
            .map(|y| {
                let (a, b) = (pixel_at(a, WIDTH, [x, y]), pixel_at(b, WIDTH, [x, y]));
                (0..3)
                    .map(|c| (decoded(a[c]) - decoded(b[c])).abs())
                    .sum::<f32>()
                    / 3.0
            })
            .sum();
        sum / rows.len() as f32
    };
    for x in [px - 34, px + 34] {
        let blurs = apart(&moved, &moved_sharp, x);
        assert!(
            blurs > 0.02,
            "upscaled, the moving plate's edge blurs {blurs} at {x}"
        );
    }
    let band = |frame: &[u8]| region(frame, WIDTH, [0, 8], [WIDTH, 48]);
    let (off, blurs) = (
        linear_distance(&band(&half), &band(&full)),
        linear_distance(&band(&full_sharp), &band(&full)),
    );
    assert!(
        off < blurs / 3.0,
        "upscaled, the turning view's stripes are {off} from the view blurred at its own size, \
         which blurs them {blurs}"
    );
}

/// [`edges_seen`] by SMAA against its reference beside the unaliased view.
///
/// It is as near the averaged 4-times view as TAA's 16th frame, and alike each frame. The canvas is
/// unaliased.
pub(crate) fn smaa_smooths_edges_in_a_frame() {
    const SIZE: u32 = EDGES_SIZE;
    const LARGER: u32 = 4;
    let antialiased = edges_seen(1, Antialiasing::Smaa, 2);
    let aliased = edges_seen(1, Antialiasing::None, 1).remove(0);
    compare(
        "smaa",
        SIZE * 2,
        SIZE,
        &side_by_side_of(&[&aliased, &antialiased[0]], SIZE, SIZE),
    );
    assert!(
        antialiased[0] == antialiased[1],
        "the second frame is as the first"
    );
    let larger = edges_seen(LARGER, Antialiasing::None, 1).remove(0);
    let truth = averaged_down(&larger, SIZE * LARGER, LARGER);
    let (smaa, drawn) = (
        linear_distance(&antialiased[0], &truth),
        linear_distance(&aliased, &truth),
    );
    assert!(
        smaa < 0.6 * drawn,
        "the view antialiased by SMAA is {smaa} from the view averaged down, and the view \
         without antialiasing {drawn}"
    );
    let canvas = |frame: &[u8]| region(frame, SIZE, [8, SIZE - 20], [12, 12]);
    assert!(
        canvas(&antialiased[0]) == canvas(&aliased),
        "the canvas shows as it does without antialiasing"
    );
}

/// A flat square turned over a grainy wall, by SMAA, against the view 8 times larger averaged down.
///
/// The wall's grain, a texel a pixel, strays from its mean by up to a seventh of the square's step. It
/// must not be taken for an edge that's filtered already: the square's edge comes at most two thirds
/// as far from how much of each pixel it covers as without antialiasing.
pub(crate) fn smaa_smooths_edges_over_a_texture() {
    const SIZE: u32 = 96;
    const LARGER: u32 = 8;
    let render = |scale: u32, antialiasing| {
        let size = SIZE * scale;
        let mut renderer = renderer(size, size);
        let mut stores = Stores::default();
        let grain: Vec<u8> = (0..SIZE * SIZE)
            .flat_map(|i| {
                let mixed = (i ^ (i >> 13)).wrapping_mul(1_274_126_177);
                let level = 30 + ((mixed ^ (mixed >> 16)) % 41) as u8;
                [level, level, level, 255]
            })
            .collect();
        let wall = (stores.textures)
            .add("wall", [SIZE; 2], grain, Mipmaps::None)
            .expect("a texture");
        let mut draws = Draws::default();
        let wall = Sprite {
            texture: Some(wall),
            sampler: Sampler::NearestClamp,
            ..Sprite::default()
        };
        draws.push_sprite(Mat4::from_scale(Vec3::splat(2.0)), wall);
        let square = Sprite {
            color: Vec3::splat(decoded(190)).extend(1.0),
            ..Sprite::default()
        };
        let turned = Mat4::from_rotation_z(0.35) * Mat4::from_scale(Vec3::splat(1.3));
        draws.push_sprite(turned, square);
        let (viewport, viewpoint) = (filling([size; 2]), Viewpoint::default());
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            antialiasing,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let truth = averaged_down(&render(LARGER, Antialiasing::None), SIZE * LARGER, LARGER);
    let drawn = linear_distance(&render(1, Antialiasing::None), &truth);
    let smaa = linear_distance(&render(1, Antialiasing::Smaa), &truth);
    assert!(
        smaa < 0.67 * drawn,
        "the view antialiased by SMAA is {smaa} from the view averaged down, and the view \
         without antialiasing {drawn}"
    );
}

/// A moving texture can change an edge by one display level. Crossing the edge detector's
/// threshold must not switch on a whole diagonal's blend in one frame.
pub(crate) fn smaa_does_not_flash_as_contrast_crosses_its_threshold() {
    let mut renderer = renderer(48, 48);
    let mut stores = Stores::default();
    let viewport = filling([48; 2]);
    let viewpoint = Viewpoint::default();
    let frames = [25, 26].map(|level| {
        let mut draws = Draws::default();
        let sprite = Sprite {
            color: Vec3::splat(decoded(level)).extend(1.0),
            ..Sprite::default()
        };
        draws.push_sprite(Mat4::from_rotation_z(0.4), sprite);
        let data = RenderData {
            antialiasing: Antialiasing::Smaa,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    });
    shut_down(renderer);
    let [before, after] = frames;
    let peak = before
        .iter()
        .zip(after)
        .map(|(a, b)| a.abs_diff(b))
        .max()
        .unwrap();
    assert!(peak <= 2, "a one-level change flashed by {peak} levels");
}

/// A weak crossing bisects a bright line. At a separate corner, green and magenta
/// have nearly equal luma, so both directions should contribute to the dark pixel.
pub(crate) fn smaa_resolves_weak_crossings_and_tied_directions() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewport = filling([SIZE; 2]);
    let viewpoint = Viewpoint::default();
    let frames = [(99, 8), (101, 10)].map(|(level, shade)| {
        let pixels: Vec<u8> = (0..SIZE * SIZE)
            .flat_map(|i| {
                let (x, y) = (i % SIZE, i / SIZE);
                let rgb = match (x, y) {
                    // The line's step crosses the detector's half-contrast threshold.
                    (0..32, 8) => [level; 3],
                    (_, 8) | (32.., 16) => [200; 3],
                    (_, 20..=39) => [0, 102, 0],
                    (0..32, 40..) => [255, 0, 255],
                    (33, 40) => [shade; 3],
                    (32, 41) => [9; 3],
                    _ => [0; 3],
                };
                [rgb[0], rgb[1], rgb[2], 255]
            })
            .collect();
        let texture = stores
            .textures
            .add("crossing", [SIZE; 2], pixels, Mipmaps::None)
            .expect("a texture");
        let mut draws = Draws::default();
        draws.push_sprite(
            Mat4::from_scale(Vec3::splat(2.0)),
            Sprite {
                texture: Some(texture),
                sampler: Sampler::NearestClamp,
                ..Sprite::default()
            },
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            antialiasing: Antialiasing::Smaa,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    });
    shut_down(renderer);
    for frame in &frames {
        let at = |x, y| pixel_at(frame, SIZE, [x, y]);
        let corner = at(32, 40);
        assert!(at(34, 8)[0] >= 198, "a weak crossing cut the line");
        assert!(at(34, 16)[0] < 185, "a solid end must still blend");
        assert!(corner[0] > 10 && corner[1] > 4, "a tied corner {corner:?}");
    }
}

/// With no tonemapper, a red channel above display white must leave a constant
/// green channel alone, even on pixels that blend across the red edge.
pub(crate) fn smaa_keeps_other_channels_when_one_clips() {
    let mut renderer = renderer(48, 48);
    let mut stores = Stores::default();
    let mut draws = Draws::default();
    draws.push_sprite(
        Mat4::from_rotation_z(0.4),
        Sprite {
            color: Vec4::new(2.0, 0.125, 0.0, 1.0),
            ..Sprite::default()
        },
    );
    let data = RenderData {
        antialiasing: Antialiasing::Smaa,
        clear_color: [0.0, 0.125, 0.0, 1.0],
        ..stores.data(filling([48; 2]), Viewpoint::default(), &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    let pixels = frame.as_chunks::<4>().0;
    assert!(
        pixels.iter().any(|p| (10..245).contains(&p[0])),
        "red blends"
    );
    assert!(
        pixels.iter().all(|p| p[1].abs_diff(encoded(0.125)) <= 1),
        "green changed"
    );
}

/// A unit disk of `segments` triangles in the XY plane facing +Z, of only positions, for
/// `flat_color.slang`.
fn disk(meshes: &mut Meshes, segments: u32) -> Mesh<[f32; 3]> {
    use math::libm::{cosf, sinf};
    let rim = (0..segments).map(|i| {
        let around = 2.0 * PI * i as f32 / segments as f32;
        [cosf(around), sinf(around), 0.0]
    });
    let corners: Vec<[f32; 3]> = std::iter::once([0.0, 0.0, 0.0]).chain(rim).collect();
    let indices: Vec<u32> = (0..segments)
        .flat_map(|i| [0, 1 + i, 1 + (i + 1) % segments])
        .collect();
    meshes.add("disk", &corners, &indices).expect("a mesh")
}

/// A disk by SMAA against the view 8 times larger averaged down.
///
/// Edge pixels show the disk's light times their coverage within bounds, per eighth and each pixel
/// (unaliased: 0.2 off). They show it alike every way. The disks are:
///
/// - 0.25;
/// - 0.02, which only a display-encoded luma finds;
/// - 1, which PBR Neutral's shoulder would darken;
/// - 16 under PBR Neutral, which linear blending would brighten;
/// - 2 under PBR Neutral graded by 0.5 after SMAA;
/// - 4 under the photographic curve, which rolls off from 0.444.
///
/// Below a render scale of 1, the upscale's filter blurs the edges. It leaves those of a disk of 16 as
/// near their coverage as those of 0.25, where filtering plain light took them for white.
pub(crate) fn smaa_blends_by_how_much_of_each_pixel_the_edge_covers() {
    const SIZE: u32 = 96;
    const LARGER: u32 = 8;
    // Each frame's green in linear light, a frame per `antialiasing` from one renderer, because
    // SMAA keeps nothing between frames.
    let render = |light: f32,
                  tonemapper,
                  slope: f32,
                  (scale, render_scale): (u32, f32),
                  antialiasing: &[Antialiasing]| {
        let size = SIZE * scale;
        let mut renderer = renderer(size, size);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let disk = disk(&mut stores.meshes, 512);
        let mut draws = Draws::default();
        let color = Vec4::new(light, light, light, 1.0);
        draws.push(disk, flat, Mat4::from_scale(Vec3::splat(1.2)), color);
        let (viewport, viewpoint) = (filling([size, size]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let frames: Vec<Vec<f32>> = (antialiasing.iter())
            .map(|&antialiasing| {
                let data = RenderData {
                    clear_color: [0.0, 0.0, 0.0, 1.0],
                    tonemapper,
                    antialiasing,
                    render_scale,
                    color_grading: ColorGrading {
                        slope: Vec3::splat(slope),
                        ..ColorGrading::IDENTITY
                    },
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
                let pixels = frame_pixels(&mut renderer);
                let green = pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|pixel| decoded(pixel[1]));
                green.collect()
            })
            .collect();
        shut_down(renderer);
        frames
    };
    // SMAA's and the unaliased frame's mean distance from coverage, per eighth from the right and
    // overall, over pixels 2% to 98% covered in the larger view; and SMAA's worst pixel.
    let distances = |light: f32, tonemapper, slope: f32, render_scale: f32| {
        let modes = [Antialiasing::Smaa, Antialiasing::None];
        let [smaa, aliased] =
            <[Vec<f32>; 2]>::try_from(render(light, tonemapper, slope, (1, render_scale), &modes))
                .expect("a frame each");
        let [larger] = <[Vec<f32>; 1]>::try_from(render(
            light,
            tonemapper,
            slope,
            (LARGER, 1.0),
            &[Antialiasing::None],
        ))
        .expect("a frame");
        let averaged = |[x, y]: [u32; 2]| {
            let (width, by) = (SIZE * LARGER, LARGER);
            let at = |(dx, dy)| larger[((y * by + dy) * width + x * by + dx) as usize];
            let under = (0..by).flat_map(|dy| (0..by).map(move |dx| (dx, dy)));
            under.map(at).sum::<f32>() / (by * by) as f32
        };
        let disk = averaged([SIZE / 2, SIZE / 2]);
        let (mut sums, mut counts, mut worst) = ([[0.0f32; 2]; 8], [0u32; 8], 0.0f32);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let covered = averaged([x, y]) / disk;
                if !(0.02..0.98).contains(&covered) {
                    continue;
                }
                let half = SIZE as f32 / 2.0;
                let (dx, dy) = (x as f32 + 0.5 - half, y as f32 + 0.5 - half);
                let eighth = (math::libm::atan2f(dy, dx) / FRAC_PI_4).round() as i32;
                let eighth = eighth.rem_euclid(8) as usize;
                let off = |frame: &[f32]| (frame[(y * SIZE + x) as usize] / disk - covered).abs();
                sums[eighth][0] += off(&smaa);
                sums[eighth][1] += off(&aliased);
                worst = worst.max(off(&smaa));
                counts[eighth] += 1;
            }
        }
        let means: Vec<[f32; 2]> = (sums.iter().zip(counts))
            .map(|(sum, count)| sum.map(|sum| sum / count as f32))
            .collect();
        let all = |i: usize| {
            let total: f32 = sums.iter().map(|sum| sum[i]).sum();
            total / counts.iter().sum::<u32>() as f32
        };
        (means, [all(0), all(1)], worst)
    };
    // SMAA's bounds: more for the dim disk, which 8 bits hold coarsely, and the bright ones under
    // PBR Neutral, whose toe darkens dim partly covered pixels.
    let cases = [
        (0.25, Tonemapper::None, 1.0, [0.1, 0.11, 0.25]),
        (0.02, Tonemapper::None, 1.0, [0.11, 0.12, 0.25]),
        (1.0, Tonemapper::None, 1.0, [0.1, 0.11, 0.25]),
        (16.0, Tonemapper::PbrNeutral, 1.0, [0.12, 0.15, 0.3]),
        (2.0, Tonemapper::PbrNeutral, 0.5, [0.12, 0.15, 0.3]),
        (4.0, Tonemapper::Photographic, 1.0, [0.1, 0.11, 0.25]),
    ];
    let [dim, bright] = [0.25, 16.0].map(|light| {
        let (_, [smaa, _], _) = distances(light, Tonemapper::PbrNeutral, 1.0, 0.75);
        smaa
    });
    assert!(
        bright < 1.2 * dim,
        "upscaled, a disk of 16's edge shows its coverage {bright} off, and one of 0.25's {dim}"
    );
    for (light, tonemapper, slope, [most, most_eighth, most_pixel]) in cases {
        let (means, all, worst) = distances(light, tonemapper, slope, 1.0);
        assert!(
            all[0] < most && all[1] > 0.2,
            "the disk of {light}'s edge shows its coverage {} off with SMAA, and {} off without \
             antialiasing, on average",
            all[0],
            all[1]
        );
        for (eighth, [antialiased, drawn]) in means.iter().enumerate() {
            assert!(
                *antialiased < most_eighth && *drawn > 0.2,
                "{eighth} eighths round from the right, the disk of {light}'s edge shows its \
                 coverage {antialiased} off with SMAA, and {drawn} off without antialiasing: \
                 {means:?}"
            );
        }
        assert!(
            worst < most_pixel,
            "a pixel of the disk of {light}'s edge shows its coverage {worst} off with SMAA"
        );
        // The disk is symmetric: its edges across and down blend alike, as do both diagonals.
        for first in [0, 1] {
            let alike = (first..8).step_by(2).map(|eighth| means[eighth][0]);
            let (least, most) = alike.fold((f32::MAX, 0.0f32), |(least, most), mean| {
                (least.min(mean), most.max(mean))
            });
            assert!(
                most < 1.2 * least,
                "the disk of {light}'s edges, every other eighth from {first}, blend unalike: \
                 {means:?}"
            );
        }
    }
}

/// A gray square turned 40°, by SMAA, against the view 8 times larger averaged down.
///
/// SMAA's diagonal patterns take the square's stepped diagonal edges. Those edges show their
/// coverage within 0.08 on average (0.11 without those patterns), and within 0.3 away from the
/// corners.
pub(crate) fn smaa_blends_along_diagonals_by_how_much_they_cover() {
    const SIZE: u32 = 96;
    const LARGER: u32 = 8;
    const TURNED: f32 = 40.0;
    const SIDE: f32 = 1.6;
    let gray = 0.25;
    // The square at `scale` times the size: its pixels' green in linear light.
    let render = |scale: u32, antialiasing| {
        let size = SIZE * scale;
        let mut renderer = renderer(size, size);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let mut draws = Draws::default();
        let turned = Mat4::from_scale_rotation_translation(
            Vec3::splat(SIDE),
            Quat::from_rotation_z(math::to_radians(TURNED)),
            Vec3::ZERO,
        );
        draws.push(square, flat, turned, Vec4::new(gray, gray, gray, 1.0));
        let (viewport, viewpoint) = (filling([size, size]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            antialiasing,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        let green = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| decoded(pixel[1]));
        green.collect::<Vec<f32>>()
    };
    let smaa = render(1, Antialiasing::Smaa);
    let larger = render(LARGER, Antialiasing::None);
    // The corners' distance from the middle, in pixels: half the view is 4 · tan(π/8) units at 4
    // away.
    let half = SIZE as f32 / 2.0;
    let corner = SIDE / SQRT_2 * half / (4.0 * math::libm::tanf(PI / 8.0));
    // Each 2% to 98% covered pixel's distance from its coverage, on the falling edges (outward
    // normals 40° and 220°) and the rising ones.
    let (mut offs, mut worst) = ([Vec::new(), Vec::new()], 0.0f32);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let under = (0..LARGER).flat_map(|dy| (0..LARGER).map(move |dx| (dx, dy)));
            let width = SIZE * LARGER;
            let at = |(dx, dy)| larger[((y * LARGER + dy) * width + x * LARGER + dx) as usize];
            let covered = under.map(at).sum::<f32>() / (LARGER * LARGER) as f32 / gray;
            if !(0.02..0.98).contains(&covered) {
                continue;
            }
            let off = (smaa[(y * SIZE + x) as usize] / gray - covered).abs();
            // From the middle, Y up.
            let at = Vec2::new(x as f32 + 0.5 - half, half - (y as f32 + 0.5));
            let around = math::to_degrees(math::libm::atan2f(at.y, at.x));
            let side = ((around - TURNED) / 90.0).round() as i32;
            offs[side.rem_euclid(2) as usize].push(off);
            let near_corner = (0..4).any(|k| {
                let way = math::to_radians(TURNED + 45.0 + 90.0 * k as f32);
                let corner = corner * Vec2::new(math::libm::cosf(way), math::libm::sinf(way));
                at.distance(corner) < 3.0
            });
            if !near_corner {
                worst = worst.max(off);
            }
        }
    }
    for (offs, edges) in offs.iter().zip(["falling", "rising"]) {
        let mean = offs.iter().sum::<f32>() / offs.len() as f32;
        assert!(
            offs.len() > 50 && mean < 0.08,
            "the square's {edges} edges, {} pixels, show their coverage {mean} off on average",
            offs.len()
        );
    }
    assert!(
        worst < 0.3,
        "a pixel of the square's edges away from its corners shows its coverage {worst} off"
    );
}

/// A turned square of red 65,504 over white as bright, graded so only a half float's two brightest
/// values show as 1.
///
/// Under SMAA all red still shows as 1, because blends reach the brightest within a write's
/// rounding. The square's green edges blend.
pub(crate) fn smaa_blends_light_up_to_a_half_floats_brightest() {
    const SIZE: u32 = 64;
    const BRIGHTEST: f32 = 65504.0;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let turned = Mat4::from_scale_rotation_translation(
        Vec3::splat(1.6),
        Quat::from_rotation_z(0.3),
        Vec3::ZERO,
    );
    draws.push(square, flat, turned, Vec4::new(BRIGHTEST, 0.0, 0.0, 1.0));
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut render = |antialiasing| {
        let data = RenderData {
            clear_color: [BRIGHTEST, BRIGHTEST, BRIGHTEST, 1.0],
            antialiasing,
            color_grading: ColorGrading {
                offset: Vec3::new(-65470.0, 0.0, 0.0),
                ..ColorGrading::IDENTITY
            },
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let aliased = render(Antialiasing::None);
    let antialiased = render(Antialiasing::Smaa);
    shut_down(renderer);
    let (aliased, antialiased) = (aliased.as_chunks::<4>().0, antialiased.as_chunks::<4>().0);
    let dim = |frame: &[[u8; 4]]| frame.iter().position(|pixel| pixel[0] != 255);
    assert_eq!(
        dim(aliased),
        None,
        "without antialiasing, every pixel's red shows as 1"
    );
    let dim = dim(antialiased);
    assert!(
        dim.is_none(),
        "pixel {dim:?}'s red, blended by SMAA, is dimmer than either side's: {:?}",
        dim.map(|i| antialiased[i])
    );
    let blended = (aliased.iter().zip(antialiased))
        .filter(|(a, b)| a[1] != b[1])
        .count();
    assert!(blended > 20, "SMAA blended {blended} pixels' green");
}

/// TAA preserves saturated HDR blue, still thin bars, and panning dark slats under exposure ramps.
///
/// - Saturated HDR blue (`B > 10`) stays finite and accurate under `history_scale != 1.0`, where
///   Rec. 709 weighing pushed YCoCg Y past 1.
/// - Still lit thin bars keep `repeats` locked across a 0.5%-per-frame exposure ramp (`4%` per
///   8-frame cycle, past `TOLD = 2%`) because `seen` rescales.
/// - Panning dark lit slats hold steady during a gradual exposure ramp without truncating negative
///   `swing` / `unsettled` deltas.
pub(crate) fn antialiasing_keeps_hdr_blue_and_thin_bars_steady_under_exposure_ramp() {
    // Part 1: Saturated HDR blue (`B > 10`) through a gradual exposure ramp (`history_scale != 1`).
    {
        const SIZE: u32 = 64;
        let mut renderer = renderer(SIZE, SIZE);
        renderer.read_light(true);
        let mut stores = Stores::default();
        let plate = model_square(&mut stores.meshes);
        let blue = stores.materials.add(&Material {
            base_color: Vec4::new(0.0, 0.0, 1.0, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        });
        let draw = MeshDraw::with_material(plate, blue, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(Mat4::from_scale(Vec3::splat(4.0)), &draw, 0);
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: Vec3::NEG_Z,
            color: Vec3::new(0.0, 0.0, 35.0),
            range: None,
            shadow_distance: None,
            size: 0.0,
        }];
        let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let ref_data = RenderData {
            antialiasing: Antialiasing::None,
            exposure: 1.5,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, ref_data);
        let center_idx = ((SIZE / 2) * SIZE + SIZE / 2) as usize;
        let expected_blue = light_read(&renderer)[center_idx].z;
        assert!(
            expected_blue > 14.0,
            "expected saturated HDR blue > 14.0 at exposure 1.5, got {expected_blue}"
        );
        for _ in 0..16 {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                exposure: 1.0,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        for step in 1..=16 {
            let exposure = 1.0 + 0.5 * step as f32 / 16.0;
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                exposure,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let hdr = light_read(&renderer);
        shut_down(renderer);
        assert!(
            hdr.iter().all(|pixel| pixel.is_finite()),
            "HDR blue under TAA exposure ramp produced non-finite pixels"
        );
        let center = hdr[center_idx];
        assert!(
            (center.z / expected_blue - 1.0).abs() < 0.02 && center.x < 0.01 && center.y < 0.01,
            "saturated HDR blue collapsed under exposure ramp: got {center:?}, expected blue \
             {expected_blue}"
        );
    }

    // Part 2: Still lit thin bars stay settled during a 0.5%-per-frame exposure ramp.
    {
        const SIZE: u32 = 64;
        const WARM: usize = 96;
        const RAMP: usize = 24;
        const MEASURED: usize = 16;
        let mut renderer = renderer(SIZE, SIZE);
        renderer.read_light(true);
        let mut stores = Stores::default();
        let plate = model_square(&mut stores.meshes);
        let bright = stores.materials.add(&Material {
            base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        });
        let dark = stores.materials.add(&Material {
            base_color: Vec4::new(0.01, 0.01, 0.01, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        });
        let bright_draw =
            MeshDraw::with_material(plate, bright, &stores.materials, &mut stores.shaders);
        let dark_draw =
            MeshDraw::with_material(plate, dark, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        let behind =
            Mat4::from_translation(Vec3::new(0.0, 0.0, -0.5)) * Mat4::from_scale(Vec3::splat(4.0));
        draws.push_draw(behind, &bright_draw, 0);
        for i in 0..5 {
            let bar = Mat4::from_scale_rotation_translation(
                Vec3::new(0.016, 2.6, 1.0),
                Quat::from_rotation_z(0.15 + 0.3 * i as f32),
                Vec3::new(-1.0 + 0.5 * i as f32, 0.0, 0.0),
            );
            draws.push_draw(bar, &dark_draw, 0);
        }
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: Vec3::NEG_Z,
            color: Vec3::splat(PI),
            range: None,
            shadow_distance: None,
            size: 0.0,
        }];
        let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..WARM {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                exposure: 1.0,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let mut normalized = Vec::with_capacity(MEASURED);
        for step in 0..RAMP {
            let exposure = math::libm::powf(1.005, (step + 1) as f32);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                exposure,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            if step >= RAMP - MEASURED {
                let frame: Vec<u8> = light_read(&renderer)
                    .into_iter()
                    .flat_map(|p| {
                        [
                            encoded((p.x / exposure).clamp(0.0, 1.0)),
                            encoded((p.y / exposure).clamp(0.0, 1.0)),
                            encoded((p.z / exposure).clamp(0.0, 1.0)),
                            255,
                        ]
                    })
                    .collect();
                normalized.push(frame);
            }
        }
        shut_down(renderer);
        let (mut worst_step, mut worst_range) = (0u8, 0u8);
        for channel in (0..(SIZE * SIZE * 4) as usize).filter(|c| c % 4 != 3) {
            let values = normalized.iter().map(|frame| frame[channel]);
            let range = values.clone().max().unwrap_or(0) - values.min().unwrap_or(0);
            worst_range = worst_range.max(range);
            for pair in normalized.windows(2) {
                worst_step = worst_step.max(pair[0][channel].abs_diff(pair[1][channel]));
            }
        }
        assert!(
            worst_step <= 2 && worst_range <= 4,
            "still lit thin bars flickered under exposure ramp: worst consecutive jump \
             {worst_step}, worst 16-frame normalized range {worst_range}"
        );
    }

    // Part 3: Panning dark lit slats under a gradual exposure ramp keep flicker protection.
    {
        const SIZE: u32 = 96;
        const WARM: usize = 64;
        const SAMPLES: usize = 6;
        let pan = Pan {
            across: 1,
            down: 1,
            over: 3,
        };
        let mut renderer = renderer(SIZE, SIZE);
        renderer.read_light(true);
        let mut stores = Stores::default();
        let plate = model_square(&mut stores.meshes);
        let bright = stores.materials.add(&Material {
            base_color: Vec4::splat(SLATS_PLATE).with_w(1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        });
        let dark = stores.materials.add(&Material {
            base_color: Vec4::splat(SLAT_LIGHT).with_w(1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        });
        let bright_draw =
            MeshDraw::with_material(plate, bright, &stores.materials, &mut stores.shaders);
        let dark_draw =
            MeshDraw::with_material(plate, dark, &stores.materials, &mut stores.shaders);
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: Vec3::NEG_Z,
            color: Vec3::splat(PI),
            range: None,
            shadow_distance: None,
            size: 0.0,
        }];
        let unit = pixels_a_unit(SIZE);
        let apart = SLATS_APART / unit;
        let half = SIZE as f32 / (2.0 * unit);
        let drawing = |frame: usize| {
            let camera = pan.seeing(frame, SIZE).position.as_vec3();
            let mut draws = Draws::default();
            let behind = Mat4::from_translation(Vec3::new(0.0, 0.0, -0.01))
                * Mat4::from_scale(Vec3::splat(800.0));
            draws.push_draw(behind, &bright_draw, 0);
            let middle = ((camera.y - camera.x * SLAT_RISE) / apart).round() as i32;
            let rows = ((half * (1.0 + SLAT_RISE) + 0.2) / apart).ceil() as i32;
            for row in middle - rows..=middle + rows {
                let slat = Mat4::from_scale_rotation_translation(
                    Vec3::new(800.0, SLAT_TALL / unit, 1.0),
                    Quat::from_rotation_z(math::libm::atanf(SLAT_RISE)),
                    Vec3::new(0.0, row as f32 * apart, 0.0),
                );
                draws.push_draw(slat, &dark_draw, 0);
            }
            draws
        };
        let viewport = filling([SIZE, SIZE]);
        let initial = drawing(0);
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            pan.seeing(0, SIZE),
            &initial,
        );
        let total = WARM + SAMPLES * pan.over;
        let mut frames = Vec::with_capacity(SAMPLES * pan.over);
        for frame in 0..total {
            let draws = drawing(frame);
            let exposure = math::libm::powf(1.005, frame as f32);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                exposure,
                ..stores.data(viewport, pan.seeing(frame, SIZE), &draws)
            };
            render_without_ui(&mut renderer, data);
            if frame >= WARM {
                let norm: Vec<u8> = light_read(&renderer)
                    .into_iter()
                    .flat_map(|p| {
                        [
                            encoded((p.x / exposure).clamp(0.0, 1.0)),
                            encoded((p.y / exposure).clamp(0.0, 1.0)),
                            encoded((p.z / exposure).clamp(0.0, 1.0)),
                            255,
                        ]
                    })
                    .collect();
                frames.push(norm);
            }
        }
        shut_down(renderer);
        let (points, over, mean) = wander(&frames, SIZE, pan, SAMPLES);
        assert!(points > 1500, "expected > 1500 aged points, got {points}");
        assert!(
            over * 20 <= points && mean <= 5.0,
            "panning dark slats under exposure ramp: of {points} points {over} ranged over 8 \
             levels, mean range {mean}"
        );
    }
}

/// Glossy thin edges and strips under a non-uniform bright-window sky hold still under TAA.
///
/// Locking `sky_noise` to TAA's 8-frame Halton phase on still views lets `repeats` settle cleanly
/// with and without ambient occlusion, keeping every channel within 2 levels over 16 frames.
pub(crate) fn antialiasing_steadies_glossy_thin_edges_under_a_non_uniform_sky() {
    const SIZE: u32 = 64;
    const SETTLE: usize = 160;
    const FRAMES: usize = 16;
    for ao in [None, Some(AmbientOcclusion::default())] {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [128, 64], |x, y| {
            if ((x / 8) + (y / 8)) % 2 == 0 {
                [12.0, 10.0, 8.0]
            } else {
                [0.04, 0.05, 0.08]
            }
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.ambient_occlusion = ao;
        let plate = model_square(&mut stores.meshes);
        let matte = stores.materials.add(&Material {
            base_color: Vec4::new(0.05, 0.05, 0.05, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        });
        let glossy = stores.materials.add(&Material {
            base_color: Vec4::new(0.95, 0.85, 0.7, 1.0),
            workflow: metallic(1.0, 0.25),
            ..Material::default()
        });
        let matte_draw =
            MeshDraw::with_material(plate, matte, &stores.materials, &mut stores.shaders);
        let glossy_draw =
            MeshDraw::with_material(plate, glossy, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        let behind =
            Mat4::from_translation(Vec3::new(0.0, 0.0, -0.5)) * Mat4::from_scale(Vec3::splat(4.0));
        draws.push_draw(behind, &matte_draw, 0);
        for i in 0..5 {
            let bar = Mat4::from_scale_rotation_translation(
                Vec3::new(0.016, 2.6, 1.0),
                Quat::from_rotation_z(0.15 + 0.3 * i as f32),
                Vec3::new(-1.0 + 0.5 * i as f32, 0.0, 0.0),
            );
            draws.push_draw(bar, &glossy_draw, 0);
        }
        let strip = Mat4::from_scale_rotation_translation(
            Vec3::new(2.4, 0.4, 1.0),
            Quat::from_rotation_x(-0.25),
            Vec3::new(0.0, -0.8, 0.1),
        );
        draws.push_draw(strip, &glossy_draw, 0);
        let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let mut drawn = Vec::with_capacity(FRAMES);
        for frame in 0..SETTLE + FRAMES {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            if frame >= SETTLE {
                drawn.push(frame_pixels(&mut renderer));
            }
        }
        shut_down(renderer);
        let brightest = drawn
            .last()
            .expect("frames")
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[0].max(p[1]).max(p[2]))
            .max()
            .unwrap_or(0);
        assert!(
            brightest > 100,
            "expected bright glossy sky reflections, got max channel {brightest}"
        );
        let (mut worst, mut at, mut moving) = (0u8, 0usize, 0usize);
        for channel in (0..(SIZE * SIZE * 4) as usize).filter(|c| c % 4 != 3) {
            let values = drawn.iter().map(|frame| frame[channel]);
            let range = values.clone().max().unwrap_or(0) - values.min().unwrap_or(0);
            if range > 2 {
                moving += 1;
            }
            if range > worst {
                (worst, at) = (range, channel / 4);
            }
        }
        let at = [at as u32 % SIZE, at as u32 / SIZE];
        assert!(
            worst <= 2,
            "with ao={ao:?}, glossy pixel at {at:?} moved {worst} levels over {FRAMES} still \
             frames ({moving} channels > 2)"
        );
    }
}

/// Still bounce-lit thin bars hold within 2 sRGB levels over 16 TAA frames, 160 frames after DDGI
/// settles. For some 90 after, an update moves a few pixels further now and then.
///
/// The back wall and thin bars face perpendicular to the directional light so all their light
/// arrives through DDGI probes. Those still update, but an update weighs too little by then to move a
/// surface out of TAA's `TOLD` (2%) window.
pub(crate) fn antialiasing_steadies_bounce_lit_thin_bars() {
    const SIZE: u32 = 64;
    const MAX_BOUNCE_SETTLE: usize = 120;
    const SETTLE_TAA: usize = 160;
    const FRAMES: usize = 16;
    let opts = Settings {
        tracing: Tracing::Best,
        bounce_light: true,
        ..settings(None)
    };
    let mut renderer = Renderer::headless_on(&harness::instance(), &opts, SIZE, SIZE)
        .expect("a bounce-light renderer");
    let mut stores = Stores::default();
    let plate = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        base_color: Vec4::new(0.85, 0.85, 0.85, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    });
    let red = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.2, 0.1, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    });
    let green = stores.materials.add(&Material {
        base_color: Vec4::new(0.2, 0.9, 0.2, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    });
    let dark = stores.materials.add(&Material {
        base_color: Vec4::new(0.02, 0.02, 0.02, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    });
    let white_draw = MeshDraw::with_material(plate, white, &stores.materials, &mut stores.shaders);
    let red_draw = MeshDraw::with_material(plate, red, &stores.materials, &mut stores.shaders);
    let green_draw = MeshDraw::with_material(plate, green, &stores.materials, &mut stores.shaders);
    let dark_draw = MeshDraw::with_material(plate, dark, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(4.0, Vec3::new(0.0, -1.5, 0.0)), &white_draw, 0);
    draws.push_draw(
        Mat4::from_translation(Vec3::new(-2.0, 0.0, 0.0))
            * Mat4::from_rotation_y(FRAC_PI_2)
            * Mat4::from_scale(Vec3::splat(4.0)),
        &red_draw,
        0,
    );
    draws.push_draw(
        Mat4::from_translation(Vec3::new(2.0, 0.0, 0.0))
            * Mat4::from_rotation_y(-FRAC_PI_2)
            * Mat4::from_scale(Vec3::splat(4.0)),
        &green_draw,
        0,
    );
    draws.push_draw(
        Mat4::from_translation(Vec3::new(0.0, 0.0, -0.5)) * Mat4::from_scale(Vec3::splat(4.0)),
        &white_draw,
        0,
    );
    for i in 0..5 {
        let bar = Mat4::from_scale_rotation_translation(
            Vec3::new(0.016, 2.6, 1.0),
            Quat::from_rotation_z(0.15 + 0.3 * i as f32),
            Vec3::new(-1.0 + 0.5 * i as f32, 0.0, 0.0),
        );
        draws.push_draw(bar, &dark_draw, 0);
    }
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Y,
        color: Vec3::splat(16.0),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let bounce = BounceLight { spacing: 0.5 };
    let mut settled = false;
    for frame in 0..MAX_BOUNCE_SETTLE {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            bounce_light: Some(bounce),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame >= 2 && !renderer.bounce_light_settling() {
            settled = true;
            break;
        }
    }
    assert!(
        settled,
        "bounce light did not settle in {MAX_BOUNCE_SETTLE} frames"
    );
    let mut drawn = Vec::with_capacity(FRAMES);
    for frame in 0..SETTLE_TAA + FRAMES {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            bounce_light: Some(bounce),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame >= SETTLE_TAA {
            drawn.push(frame_pixels(&mut renderer));
        }
    }
    shut_down(renderer);
    let last = drawn.last().expect("frames");
    let mean_level: f32 = last
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| f32::from(p[0]) + f32::from(p[1]) + f32::from(p[2]))
        .sum::<f32>()
        / (3 * SIZE * SIZE) as f32;
    assert!(
        mean_level > 40.0,
        "expected bounce-lit back wall mean > 40 sRGB levels, got {mean_level:.1}"
    );
    let (mut worst, mut at, mut moving) = (0u8, 0usize, 0usize);
    for channel in (0..(SIZE * SIZE * 4) as usize).filter(|c| c % 4 != 3) {
        let values = drawn.iter().map(|frame| frame[channel]);
        let range = values.clone().max().unwrap_or(0) - values.min().unwrap_or(0);
        if range > 2 {
            moving += 1;
        }
        if range > worst {
            (worst, at) = (range, channel / 4);
        }
    }
    let at = [at as u32 % SIZE, at as u32 / SIZE];
    assert!(
        worst <= 2,
        "bounce-lit pixel at {at:?} moved {worst} levels over {FRAMES} still frames ({moving} \
         channels > 2)"
    );
}

/// Moving `AlphaMode::Blend` models and 3D lines show crisply and leave no trail under TAA.
///
/// Reactive coverage written to `motion.w` (and dilated 3 by 3 in `taa.slang`) keeps moving
/// blended geometry responsive on its leading edge while clearing pixels behind its trailing edge.
pub(crate) fn antialiasing_leaves_no_trail_behind_blended_models_and_lines() {
    const SIZE: u32 = 64;
    const STILL: usize = 32;
    const MOVES: usize = 18;
    const SPEED: f32 = 2.5;
    // Pixels a unit at z = 0.1, 3.9 from the camera whose view is a quarter turn tall.
    let unit = SIZE as f32 / (2.0 * 3.9 * math::libm::tanf(PI / 8.0));
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = seeing_from(Vec3::ZERO);

    // Case 1: Moving AlphaMode::Blend model over a settled bright plate.
    {
        const HALF: f32 = 0.15;
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let bg_square = square(&mut stores.meshes);
        let model = model_square(&mut stores.meshes);
        let blended = stores.materials.add(&Material {
            base_color: Vec4::new(0.05, 0.1, 0.8, 0.8),
            alpha: AlphaMode::Blend,
            unlit: true,
            ..Material::default()
        });
        let draw = MeshDraw::with_material(model, blended, &stores.materials, &mut stores.shaders);
        let x_at = |frame: usize| -1.1 + SPEED * frame as f32 / unit;
        let drawing = |frame: usize| {
            let mut draws = Draws::default();
            bright_plate(&mut draws, bg_square, flat);
            let placed = Mat4::from_translation(Vec3::new(x_at(frame), 0.0, 0.1))
                * Mat4::from_scale(Vec3::splat(2.0 * HALF));
            draws.push_draw(placed, &draw, 1);
            draws
        };
        let initial = drawing(0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &initial);
        for frame in (0..STILL).map(|_| 0).chain(0..=MOVES) {
            let draws = drawing(frame);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        let center_x = SIZE as f32 / 2.0 + x_at(MOVES) * unit;
        let center = pixel_at(&pixels, SIZE, [center_x.round() as u32, SIZE / 2]);
        assert!(
            center[1] + 40 < PLATE[1],
            "moving blended model barely showed at center ({center:?} over plate {PLATE:?})"
        );
        let reach = HALF * unit + 3.5;
        let trailing: Vec<[u32; 2]> = (0..SIZE * SIZE)
            .map(|i| [i % SIZE, i / SIZE])
            .filter(|&[x, y]| {
                (x as f32 + 0.5 - center_x).abs() > reach
                    && !close(pixel_at(&pixels, SIZE, [x, y]), PLATE)
            })
            .collect();
        assert!(
            trailing.is_empty(),
            "moving AlphaMode::Blend model at x={center_x:.1} trailed at {trailing:?}"
        );
    }

    // Case 2: Moving 3D line over a settled bright plate.
    {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let bg_square = square(&mut stores.meshes);
        let x_at = |frame: usize| -1.1 + SPEED * frame as f32 / unit;
        let drawing = |stores: &mut Stores, frame: usize| {
            let mut draws = Draws::default();
            bright_plate(&mut draws, bg_square, flat);
            let x = x_at(frame);
            let line = Line {
                from: Vec3::new(x, -0.9, 0.1),
                to: Vec3::new(x, 0.9, 0.1),
                color: Vec4::new(0.05, 0.1, 0.8, 1.0),
                width: 3.0,
            };
            draws.push_line(&mut stores.shaders, Mat4::IDENTITY, line, 1);
            draws
        };
        let initial = drawing(&mut stores, 0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &initial);
        for frame in (0..STILL).map(|_| 0).chain(0..=MOVES) {
            let draws = drawing(&mut stores, frame);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        let line_x = SIZE as f32 / 2.0 + x_at(MOVES) * unit;
        let center = pixel_at(&pixels, SIZE, [line_x.round() as u32, SIZE / 2]);
        assert!(
            center[1] + 40 < PLATE[1],
            "moving 3D line barely showed at center ({center:?} over plate {PLATE:?})"
        );
        let trailing: Vec<[u32; 2]> = (0..SIZE * SIZE)
            .map(|i| [i % SIZE, i / SIZE])
            .filter(|&[x, y]| {
                (x as f32 + 0.5 - line_x).abs() > 4.5
                    && !close(pixel_at(&pixels, SIZE, [x, y]), PLATE)
            })
            .collect();
        assert!(
            trailing.is_empty(),
            "moving 3D line at x={line_x:.1} trailed at {trailing:?}"
        );
    }
}

/// A TAAU cut frame at `render_scale = 0.5` is Catmull-Rom smooth without 2x2 blocks or ringing.
///
/// Without history, `taa.slang` samples drawn colors by clamped Catmull-Rom so cut frames match
/// spatial upscaling smoothly across 2x2 drawn-pixel blocks instead of showing blocky steps.
pub(crate) fn antialiasing_upscaling_cut_frame_is_smooth() {
    const SIZE: u32 = 64;
    const LARGER: u32 = 4;
    const BEFORE: usize = 8;
    let color = Vec4::new(0.85, 0.85, 0.95, 1.0);
    let turned = Mat4::from_scale_rotation_translation(
        Vec3::splat(1.3),
        Quat::from_rotation_z(0.35),
        Vec3::ZERO,
    );
    let render_cut = || {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let mut draws = Draws::default();
        draws.push(square, flat, turned, color);
        let viewport = filling([SIZE, SIZE]);
        let away = seeing_from(Vec3::new(-1.5, 0.3, 0.0));
        let target = seeing_from(Vec3::ZERO);
        settle(&mut renderer, &mut stores, viewport, away, &draws);
        for _ in 0..BEFORE {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                render_scale: 0.5,
                ..stores.data(viewport, away, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            render_scale: 0.5,
            cut: true,
            ..stores.data(viewport, target, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let render_single = |scale: u32, render_scale: f32| {
        let size = SIZE * scale;
        let mut renderer = renderer(size, size);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let mut draws = Draws::default();
        draws.push(square, flat, turned, color);
        let (viewport, viewpoint) = (filling([size, size]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            antialiasing: Antialiasing::None,
            render_scale,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let cut_frame = render_cut();
    let spatial = render_single(1, 0.5);
    let truth = averaged_down(&render_single(LARGER, 1.0), SIZE * LARGER, LARGER);

    let luma = |x: u32, y: u32| {
        let p = pixel_at(&cut_frame, SIZE, [x, y]);
        luminance(Vec3::new(decoded(p[0]), decoded(p[1]), decoded(p[2])))
    };
    let (mut within_x, mut across_x) = (0.0f32, 0.0f32);
    for y in 0..SIZE {
        for u in 1..SIZE / 2 - 1 {
            within_x += (luma(2 * u + 1, y) - luma(2 * u, y)).abs();
            across_x += (luma(2 * u, y) - luma(2 * u - 1, y)).abs();
        }
    }
    let (mut within_y, mut across_y) = (0.0f32, 0.0f32);
    for x in 0..SIZE {
        for v in 1..SIZE / 2 - 1 {
            within_y += (luma(x, 2 * v + 1) - luma(x, 2 * v)).abs();
            across_y += (luma(x, 2 * v) - luma(x, 2 * v - 1)).abs();
        }
    }
    assert!(
        across_x > 1.0 && across_y > 1.0,
        "expected visible edges in cut frame (across_x={across_x}, across_y={across_y})"
    );
    assert!(
        within_x > 0.50 * across_x && within_y > 0.50 * across_y,
        "TAAU cut frame is 2x2 blocky: within_x/across_x={:.3}, within_y/across_y={:.3}",
        within_x / across_x,
        within_y / across_y
    );
    let from_spatial = linear_distance(&cut_frame, &spatial);
    let from_truth = linear_distance(&cut_frame, &truth);
    assert!(
        from_spatial < 0.03 && from_truth < 0.03,
        "TAAU cut frame strayed: {from_spatial} from spatial upscale, {from_truth} from 4x truth"
    );
    let square_srgb = [encoded(color.x), encoded(color.y), encoded(color.z), 255];
    let bounds: [(u8, u8); 4] = std::array::from_fn(|c| {
        (
            square_srgb[c].min(CLEARED[c]),
            square_srgb[c].max(CLEARED[c]),
        )
    });
    let outside = cut_frame.as_chunks::<4>().0.iter().position(|pixel| {
        pixel
            .iter()
            .zip(bounds)
            .any(|(&v, (least, most))| v < least.saturating_sub(2) || v > most.saturating_add(2))
    });
    assert!(
        outside.is_none(),
        "TAAU cut frame rang outside {bounds:?} at pixel {outside:?}"
    );
}

/// TAAU at `render_scale = 0.5` rejects stale history on newly disoccluded high-contrast stripes.
///
/// A bright opaque plate at `z = -2` sweeps 20 shown pixels per frame across 5-shown-pixel-wide
/// light/dark background stripes at `z = -5`. Previous-frame depth rejection clears the stale
/// bright plate history so a newly uncovered dark stripe resolves cleanly without ghosting.
pub(crate) fn antialiasing_upscaling_rejects_disoccluded_history_over_stripes() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 96;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    let fov = PI / 3.0;
    let viewpoint = Viewpoint {
        projection: Projection::Perspective { fov, near: 0.1 },
        ..Viewpoint::default()
    };
    let viewport = filling(SIZE);
    let px_at = |depth: f32| 2.0 * depth * math::libm::tanf(fov * 0.5) / HEIGHT as f32;
    let bg_px = px_at(5.0);
    let fg_px = px_at(2.0);
    let stripe_w = 5.0 * bg_px;
    let plate_w = 60.0 * fg_px;
    let plate_h = 60.0 * fg_px;

    let render_sweep = |render_scale: f32| {
        let mut renderer = renderer(WIDTH, HEIGHT);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let plain = square(&mut stores.meshes);
        let plate_mesh = model_square(&mut stores.meshes);
        let plate_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.95, 0.95, 0.95, 1.0),
            unlit: true,
            ..Material::default()
        });
        let plate_draw = MeshDraw::with_material(
            plate_mesh,
            plate_mat,
            &stores.materials,
            &mut stores.shaders,
        );
        let mut draws = Draws::default();
        draws.draw_scene();
        for stripe in -18i32..18 {
            let x = (stripe as f32 + 0.5) * stripe_w;
            let at = Mat4::from_scale_rotation_translation(
                Vec3::new(stripe_w, 6.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(x, 0.0, -5.0),
            );
            let shade = if stripe.rem_euclid(2) == 0 {
                0.85
            } else {
                0.03
            };
            draws.push(plain, flat, at, Vec4::new(shade, shade, shade, 1.0));
        }
        // Plate left edge advances 20 shown pixels per frame: 20, 40, 60, 80.
        // Pixels x = 60..80 are covered on frames 0..=2 and freshly uncovered on frame 3.
        let plate_at = |frame: usize| {
            let left_px = 20.0 + 20.0 * frame as f32;
            let center_px = left_px + 30.0 - WIDTH as f32 * 0.5;
            Mat4::from_scale_rotation_translation(
                Vec3::new(plate_w, plate_h, 1.0),
                Quat::IDENTITY,
                Vec3::new(center_px * fg_px, 0.0, -2.0),
            )
        };
        stores.scene.set(0, plate_at(0), &plate_draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for frame in 0..=3 {
            stores.scene.set(0, plate_at(frame), &plate_draw, 1);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                render_scale,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };

    let full = render_sweep(1.0);
    let half = render_sweep(0.5);
    let y = HEIGHT / 2;
    // Stripe -3 spans shown x = 65..70 (dark); stripe -2 spans x = 70..75 (bright).
    let dark_full = pixel_at(&full, WIDTH, [67, y])[0];
    let dark_half = (66..=68)
        .map(|x| pixel_at(&half, WIDTH, [x, y])[0])
        .min()
        .expect("dark stripe interior");
    let bright_half = (71..=73)
        .map(|x| pixel_at(&half, WIDTH, [x, y])[0])
        .max()
        .expect("bright stripe interior");
    assert!(
        dark_full < 65,
        "expected full-scale disoccluded dark stripe under 65, got {dark_full}"
    );
    assert!(
        dark_half <= dark_full + 20 && dark_half < 85,
        "TAAU kept bright plate ghost over disoccluded dark stripe: half={dark_half}, \
         full={dark_full}"
    );
    assert!(
        bright_half > 190,
        "expected disoccluded bright stripe above 190, got {bright_half}"
    );
}

/// TAA applies a `-0.5` texture mip bias at `render_scale = 1.0` while leaving the canvas unbiased.
///
/// A 64x64 texture with solid colored mip levels (level 0 red, level 1 green, level 2 blue) is
/// drawn onto a 32x32 view sprite (base LOD 1.0), 43x43 opaque and masked meshes (base LOD 0.574),
/// and a 32x32 canvas sprite. Without TAA, the sprites sample level 1 green and the meshes stay
/// green-dominant (LOD 0.574); under TAA (`-0.5` bias), the view sprite samples ~LOD 0.5 (half red,
/// half green), the meshes shift to ~LOD 0.074 (strongly red-dominant even under NVIDIA's default
/// anisotropic trilinear optimization, which remaps `frac(LOD)` as `min(2 * frac, 1)` to ~0.148)
/// on both visibility-buffer and forward paths, and the canvas sprite stays unbiased level 1 green.
pub(crate) fn antialiasing_biases_texture_mips_under_taa() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 48;
    let viewport = filling([WIDTH, HEIGHT]);
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let colors: [[u8; 4]; 7] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 255, 255],
        [255, 255, 255, 255],
        [255, 255, 255, 255],
        [255, 255, 255, 255],
    ];
    let mut mip_texels = Vec::new();
    for (level, color) in colors.into_iter().enumerate() {
        let side = 64u32 >> level;
        for _ in 0..side * side {
            mip_texels.extend_from_slice(&color);
        }
    }
    let placed = |center_x: f32, side: f32| {
        let center = Vec3::new(
            center_x - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - 24.0,
            0.0,
        );
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(side, side, 1.0))
    };

    for visibility_buffer in [true, false] {
        let settings = Settings {
            visibility_buffer,
            ..settings(None)
        };
        let instance = harness::instance();
        let mut renderer =
            Renderer::headless_on(&instance, &settings, WIDTH, HEIGHT).expect("a renderer");
        let mut stores = Stores::default();
        let texture = stores
            .textures
            .add("colored mips", [64, 64], &mip_texels, Texels::ColorLevels)
            .expect("a mipmapped texture");
        let sprite = Sprite {
            texture: Some(texture),
            ..Sprite::default()
        };
        let square = model_square(&mut stores.meshes);
        let mut draws = Draws::default();
        draws.push_sprite(placed(24.0, 32.0), sprite);
        for (alpha, center_x) in [
            (AlphaMode::Opaque, 70.0),
            (AlphaMode::Mask { cutoff: 0.5 }, 120.0),
        ] {
            let material = stores.materials.add(&Material {
                base_color_texture: Sampled::of(texture),
                alpha,
                unlit: true,
                ..Material::default()
            });
            let model =
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
            draws.push_draw(placed(center_x, 43.0), &model, 0);
        }
        let mut canvas = Draws::default();
        canvas.push_sprite(
            Mat4::from_translation(Vec3::new(172.0, 24.0, 0.0))
                * Mat4::from_scale(Vec3::new(32.0, 32.0, 1.0)),
            sprite,
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let mut render_mode = |antialiasing, frames| {
            for _ in 0..frames {
                let data = RenderData {
                    antialiasing,
                    canvas: &canvas,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            frame_pixels(&mut renderer)
        };
        let without = render_mode(Antialiasing::None, 2);
        let with_taa = render_mode(Antialiasing::Taa, 10);
        shut_down(renderer);

        let sprite_center = [24, 24];
        let mesh_centers = [[70, 24], [120, 24]];
        let canvas_center = [172, 24];
        for pixel in [sprite_center, canvas_center] {
            let p = pixel_at(&without, WIDTH, pixel);
            assert!(
                p[0] <= 5 && p[1] >= 250 && p[2] <= 5,
                "without TAA (visibility_buffer={visibility_buffer}) {pixel:?} expected level 1 \
                 green, got {p:?}"
            );
        }
        for pixel in mesh_centers {
            let p = pixel_at(&without, WIDTH, pixel);
            let (r, g, b) = (decoded(p[0]), decoded(p[1]), decoded(p[2]));
            assert!(
                g >= 0.52 && r <= 0.48 && b < 0.02,
                "without TAA (visibility_buffer={visibility_buffer}) {pixel:?} expected \
                 green-dominant ~LOD 0.57, got {p:?} (linear [{r:.3}, {g:.3}, {b:.3}])"
            );
        }
        let sp = pixel_at(&with_taa, WIDTH, sprite_center);
        let (r, g, b) = (decoded(sp[0]), decoded(sp[1]), decoded(sp[2]));
        assert!(
            (0.42..=0.58).contains(&r) && (0.42..=0.58).contains(&g) && b < 0.02,
            "under TAA (visibility_buffer={visibility_buffer}) sprite {sprite_center:?} expected \
             ~LOD 0.5 mix of red and green, got {sp:?} (linear [{r:.3}, {g:.3}, {b:.3}])"
        );
        for pixel in mesh_centers {
            let p = pixel_at(&with_taa, WIDTH, pixel);
            let (r, g, b) = (decoded(p[0]), decoded(p[1]), decoded(p[2]));
            assert!(
                r >= 0.78 && g <= 0.22 && b < 0.02,
                "under TAA (visibility_buffer={visibility_buffer}) {pixel:?} expected \
                 strongly red-dominant ~LOD 0.07, got {p:?} (linear [{r:.3}, {g:.3}, {b:.3}])"
            );
        }
        let canvas_taa = pixel_at(&with_taa, WIDTH, canvas_center);
        assert!(
            canvas_taa[0] <= 5 && canvas_taa[1] >= 250 && canvas_taa[2] <= 5,
            "canvas under TAA (visibility_buffer={visibility_buffer}) should stay unbiased green, \
             got {canvas_taa:?}"
        );
    }
}

/// Static thin glass, blended overlays, and SSR-coupled glossy detail settle cleanly under TAA.
///
/// Reactive coverage in `motion.w` keeps moving blended geometry trail-free, while still views
/// lock onto repeating Halton cycles within `TOLD` (floored at 0.01 weighed luma) so static glass
/// panes, decals, and mutually reflecting glossy surfaces settle instead of oscillating. Also
/// verifies a moving dark bar seen through static glass leaves no trail once settled.
pub(crate) fn antialiasing_steadies_still_glass_and_blended_detail() {
    const SIZE: u32 = 64;
    const SETTLE: usize = 160;
    const FRAMES: usize = 16;
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));

    // Case 1 & 2: Static thin glass and static AlphaMode::Blend overlay over sub-pixel thin bars.
    for (label, material) in [
        (
            "thin glass",
            Material {
                base_color: Vec4::new(0.95, 0.95, 0.95, 1.0),
                workflow: metallic(0.0, 0.0),
                double_sided: true,
                transmission: 0.9,
                ..Material::default()
            },
        ),
        (
            "blended overlay",
            Material {
                base_color: Vec4::new(0.2, 0.3, 0.4, 0.5),
                alpha: AlphaMode::Blend,
                unlit: true,
                ..Material::default()
            },
        ),
    ] {
        let mut renderer = renderer(SIZE, SIZE);
        // A light is required so thin glass transmits rather than falling back to unlit opaque.
        let mut stores = Stores {
            lights: vec![RenderLight {
                kind: RenderLightKind::Directional,
                position: Vec3::ZERO,
                direction: Vec3::new(0.0, -0.5, -1.0).normalize(),
                color: Vec3::splat(1.0),
                range: None,
                shadow_distance: None,
                size: 0.0,
            }],
            ..Stores::default()
        };
        let mut draws = thin_bars(&mut stores);
        let pane_mesh = model_square(&mut stores.meshes);
        let pane_mat = stores.materials.add(&material);
        let pane_draw =
            MeshDraw::with_material(pane_mesh, pane_mat, &stores.materials, &mut stores.shaders);
        let pane_at =
            Mat4::from_translation(Vec3::new(0.0, 0.0, 0.2)) * Mat4::from_scale(Vec3::splat(3.5));
        draws.push_draw(pane_at, &pane_draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let mut drawn = Vec::with_capacity(FRAMES);
        for frame in 0..SETTLE + FRAMES {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            if frame >= SETTLE {
                drawn.push(frame_pixels(&mut renderer));
            }
        }
        shut_down(renderer);
        let (mut worst, mut at, mut moving) = (0u8, 0usize, 0usize);
        for channel in (0..(SIZE * SIZE * 4) as usize).filter(|c| c % 4 != 3) {
            let values = drawn.iter().map(|frame| frame[channel]);
            let range = values.clone().max().unwrap_or(0) - values.min().unwrap_or(0);
            if range > 2 {
                moving += 1;
            }
            if range > worst {
                (worst, at) = (range, channel / 4);
            }
        }
        let at = [at as u32 % SIZE, at as u32 / SIZE];
        assert!(
            worst <= 2,
            "{label}: pixel at {at:?} moved {worst} levels over {FRAMES} still frames ({moving} \
             channels > 2)"
        );
    }

    // Case 3: Moving opaque bar seen behind settled static thin glass leaves no trail.
    {
        const STILL: usize = 32;
        const MOVES: usize = 18;
        const SPEED: f32 = 2.5;
        const HALF: f32 = 0.15;
        let unit = SIZE as f32 / (2.0 * 3.9 * math::libm::tanf(PI / 8.0));
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores {
            lights: vec![RenderLight {
                kind: RenderLightKind::Directional,
                position: Vec3::ZERO,
                direction: Vec3::new(0.0, -0.5, -1.0).normalize(),
                color: Vec3::splat(1.0),
                range: None,
                shadow_distance: None,
                size: 0.0,
            }],
            ..Stores::default()
        };
        let flat = flat_shader(&mut stores.shaders);
        let bg_square = square(&mut stores.meshes);
        let pane_mesh = model_square(&mut stores.meshes);
        let glass_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.95, 0.95, 0.95, 1.0),
            workflow: metallic(0.0, 0.0),
            double_sided: true,
            transmission: 0.9,
            ..Material::default()
        });
        let glass_draw =
            MeshDraw::with_material(pane_mesh, glass_mat, &stores.materials, &mut stores.shaders);
        let pane_at =
            Mat4::from_translation(Vec3::new(0.0, 0.0, 0.25)) * Mat4::from_scale(Vec3::splat(3.5));
        let x_at = |frame: usize| -1.1 + SPEED * frame as f32 / unit;
        let drawing = |frame: Option<usize>| {
            let mut draws = Draws::default();
            bright_plate(&mut draws, bg_square, flat);
            if let Some(frame) = frame {
                let placed = Mat4::from_translation(Vec3::new(x_at(frame), 0.0, 0.1))
                    * Mat4::from_scale(Vec3::splat(2.0 * HALF));
                draws.push(bg_square, flat, placed, Vec4::new(0.02, 0.02, 0.02, 1.0));
            }
            draws.push_draw(pane_at, &glass_draw, 2);
            draws
        };
        let empty = drawing(None);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &empty);
        for _ in 0..STILL {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &empty)
            };
            render_without_ui(&mut renderer, data);
        }
        let background = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        for frame in (0..STILL).map(|_| 0).chain(0..=MOVES) {
            let draws = drawing(Some(frame));
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        let center_x = SIZE as f32 / 2.0 + x_at(MOVES) * unit;
        let reach = HALF * unit + 3.5;
        let trailing: Vec<[u32; 2]> = (0..SIZE * SIZE)
            .map(|i| [i % SIZE, i / SIZE])
            .filter(|&[x, y]| {
                (x as f32 + 0.5 - center_x).abs() > reach
                    && !close(pixel_at(&pixels, SIZE, [x, y]), background)
            })
            .collect();
        assert!(
            trailing.is_empty(),
            "moving bar behind static glass at x={center_x:.1} trailed at {trailing:?}"
        );
    }

    // Case 4: Two facing glossy corner walls with sub-pixel detail and thin glass settle cleanly
    // under SSR + TAA instead of oscillating through `reflections kept` when `seen` uses `TOLD`
    // with its dark floor.
    {
        const SSR_SETTLE: usize = 160;
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores {
            lights: vec![RenderLight {
                kind: RenderLightKind::Directional,
                position: Vec3::ZERO,
                direction: Vec3::new(0.0, -0.3, -1.0).normalize(),
                color: Vec3::splat(2.0),
                range: None,
                shadow_distance: None,
                size: 0.0,
            }],
            ..Stores::default()
        };
        let plate = model_square(&mut stores.meshes);
        let sky = sky_texture(&mut stores.textures, [32, 16], |x, _| {
            if x % 4 < 2 {
                [8.0, 8.0, 8.0]
            } else {
                [0.02, 0.02, 0.02]
            }
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let dark_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.01, 0.01, 0.01, 1.0),
            workflow: metallic(0.0, 0.95),
            specular: 0.0,
            ..Material::default()
        });
        let glossy_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
            workflow: metallic(1.0, 0.04),
            ..Material::default()
        });
        let glass_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.95, 0.95, 0.95, 1.0),
            workflow: metallic(0.0, 0.04),
            double_sided: true,
            transmission: 0.9,
            ..Material::default()
        });
        let dark_draw =
            MeshDraw::with_material(plate, dark_mat, &stores.materials, &mut stores.shaders);
        let glossy_draw =
            MeshDraw::with_material(plate, glossy_mat, &stores.materials, &mut stores.shaders);
        let glass_draw =
            MeshDraw::with_material(plate, glass_mat, &stores.materials, &mut stores.shaders);

        let mut draws = Draws::default();
        // Facing dark corner walls covered with sub-pixel glossy bars that reflect each other
        // through `reflections kept`, plus thin glass in front.
        let left_rot = Quat::from_rotation_y(0.96);
        let right_rot = Quat::from_rotation_y(-0.96);
        let left_wall = Mat4::from_scale_rotation_translation(
            Vec3::new(2.2, 2.4, 1.0),
            left_rot,
            Vec3::new(-0.65, 0.0, -0.1),
        );
        let right_wall = Mat4::from_scale_rotation_translation(
            Vec3::new(2.2, 2.4, 1.0),
            right_rot,
            Vec3::new(0.65, 0.0, -0.1),
        );
        draws.push_draw(left_wall, &dark_draw, 0);
        draws.push_draw(right_wall, &dark_draw, 0);
        for i in 0..9 {
            let t = -0.8 + 0.2 * i as f32;
            let l_bar = left_wall
                * Mat4::from_translation(Vec3::new(t * 0.45, 0.0, 0.02))
                * Mat4::from_rotation_z(0.15)
                * Mat4::from_scale(Vec3::new(0.012, 0.95, 1.0));
            let r_bar = right_wall
                * Mat4::from_translation(Vec3::new(t * 0.45, 0.0, 0.02))
                * Mat4::from_rotation_z(-0.15)
                * Mat4::from_scale(Vec3::new(0.012, 0.95, 1.0));
            draws.push_draw(l_bar, &glossy_draw, 0);
            draws.push_draw(r_bar, &glossy_draw, 0);
        }
        let pane_at = Mat4::from_scale_rotation_translation(
            Vec3::new(2.8, 2.4, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 0.0, 0.9),
        );
        draws.push_draw(pane_at, &glass_draw, 1);

        let ssr_view = Viewpoint {
            position: DVec3::new(0.0, 0.0, 3.2),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
            ..Viewpoint::default()
        };
        settle(&mut renderer, &mut stores, viewport, ssr_view, &draws);
        let mut drawn = Vec::with_capacity(FRAMES);
        for frame in 0..SSR_SETTLE + FRAMES {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                reflections: Some(Reflections::default()),
                ..stores.data(viewport, ssr_view, &draws)
            };
            render_without_ui(&mut renderer, data);
            if frame >= SSR_SETTLE {
                drawn.push(frame_pixels(&mut renderer));
            }
        }
        shut_down(renderer);
        let right_brightest = (0..SIZE)
            .flat_map(|y| (SIZE / 2 + 2..SIZE - 2).map(move |x| [x, y]))
            .map(|p| {
                let c = pixel_at(drawn.last().expect("frames"), SIZE, p);
                c[0].max(c[1]).max(c[2])
            })
            .max()
            .unwrap_or(0);
        assert!(
            right_brightest > 25,
            "expected SSR reflection of left bars on right glossy wall, got max {right_brightest}"
        );
        let (mut worst_range, mut at, mut moving) = (0u8, 0usize, 0usize);
        for channel in (0..(SIZE * SIZE * 4) as usize).filter(|c| c % 4 != 3) {
            let values = drawn.iter().map(|frame| frame[channel]);
            let range = values.clone().max().unwrap_or(0) - values.min().unwrap_or(0);
            if range > 2 {
                moving += 1;
            }
            if range > worst_range {
                (worst_range, at) = (range, channel / 4);
            }
        }
        let at = [at as u32 % SIZE, at as u32 / SIZE];
        assert!(
            worst_range <= 2,
            "still SSR corner + glass: pixel at {at:?} moved {worst_range} levels over {FRAMES} \
             still frames ({moving} channels > 2)"
        );
    }
}

/// After a camera move stops, static scene glass and dark edges beside bright highlights settle
/// smoothly without strobing until `repeats` locks, while moving scene glass keeps full reactive
/// coverage.
pub(crate) fn antialiasing_settles_smoothly_after_camera_stops_on_scene_glass_and_highlights() {
    const SIZE: u32 = 64;
    let viewport = filling([SIZE, SIZE]);

    // Case 1: Tracked static scene thin glass over thin dark bars after a camera pan stops.
    // On still frames, tracked static glass omits reactive `motion.w`, so Cycle 2 (`s = 8..=14`,
    // before `repeats` locks at `s = 15`) settles without reactive strobing or a lock-in cliff.
    {
        const MOVES: usize = 10;
        const STOPPED: usize = 16;
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores {
            lights: vec![RenderLight {
                kind: RenderLightKind::Directional,
                position: Vec3::ZERO,
                direction: Vec3::new(0.0, -0.5, -1.0).normalize(),
                color: Vec3::splat(1.0),
                range: None,
                shadow_distance: None,
                size: 0.0,
            }],
            ..Stores::default()
        };
        let mut draws = thin_bars(&mut stores);
        draws.draw_scene();
        let pane_mesh = model_square(&mut stores.meshes);
        let glass_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.95, 0.95, 0.95, 1.0),
            workflow: metallic(0.0, 0.0),
            double_sided: true,
            transmission: 0.9,
            ..Material::default()
        });
        let glass_draw =
            MeshDraw::with_material(pane_mesh, glass_mat, &stores.materials, &mut stores.shaders);
        let pane_at =
            Mat4::from_translation(Vec3::new(0.0, 0.0, 0.2)) * Mat4::from_scale(Vec3::splat(3.5));
        stores.scene.set(0, pane_at, &glass_draw, 1);

        let step = 0.4 / pixels_a_unit(SIZE);
        let view_at = |frame: usize| {
            let moved = frame.min(MOVES) as f32 - MOVES as f32;
            seeing_from(Vec3::new(step * moved, 0.0, 0.0))
        };
        settle(&mut renderer, &mut stores, viewport, view_at(0), &draws);
        let mut frames = Vec::with_capacity(MOVES + STOPPED + 1);
        for frame in 0..=MOVES + STOPPED {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, view_at(frame), &draws)
            };
            render_without_ui(&mut renderer, data);
            frames.push(frame_pixels(&mut renderer));
        }
        shut_down(renderer);

        // `frames[MOVES]` is the final moving frame (`s = 0`); `frames[MOVES + s]` is still `s`.
        // Without `camera_moved` gating on tracked static glass, Cycle 2 (`s = 8..=14`) strobes
        // at ~480 pixel-frames > 10 (worst ~60); with it, Cycle 2 stays around 16 (worst ~29).
        let mut worst_pre_lock = 0u8;
        let mut jumping_pre_lock = 0usize;
        for s in 8..=14 {
            let prev = &frames[MOVES + s - 1];
            let cur = &frames[MOVES + s];
            for (a, b) in prev
                .as_chunks::<4>()
                .0
                .iter()
                .zip(cur.as_chunks::<4>().0.iter())
            {
                let diff = a[0]
                    .abs_diff(b[0])
                    .max(a[1].abs_diff(b[1]))
                    .max(a[2].abs_diff(b[2]));
                worst_pre_lock = worst_pre_lock.max(diff);
                if diff > 10 {
                    jumping_pre_lock += 1;
                }
            }
        }
        assert!(
            worst_pre_lock <= 35 && jumping_pre_lock <= 40,
            "static scene thin glass strobed during Cycle 2 before repeats locked: worst \
             frame-to-frame jump {worst_pre_lock}, {jumping_pre_lock} pixel-frames > 10"
        );
    }

    // Case 2: A tracked moving `Scene` refracting-glass model on a still camera stays reactive via
    // `any(input.moved != 0.0)`, showing crisply and leaving no trail.
    {
        const STILL: usize = 24;
        const MOVES: usize = 16;
        const SPEED: f32 = 2.5;
        const HALF: f32 = 0.15;
        let unit = SIZE as f32 / (2.0 * 3.9 * math::libm::tanf(PI / 8.0));
        let viewpoint = seeing_from(Vec3::ZERO);
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores {
            lights: vec![RenderLight {
                kind: RenderLightKind::Directional,
                position: Vec3::ZERO,
                direction: Vec3::new(0.0, -0.5, -1.0).normalize(),
                color: Vec3::splat(1.0),
                range: None,
                shadow_distance: None,
                size: 0.0,
            }],
            ..Stores::default()
        };
        let flat = flat_shader(&mut stores.shaders);
        let bg_square = square(&mut stores.meshes);
        let model = model_square(&mut stores.meshes);
        let tinted_glass = stores.materials.add(&Material {
            base_color: Vec4::new(0.05, 0.1, 0.8, 1.0),
            workflow: metallic(0.0, 0.05),
            double_sided: true,
            transmission: 0.4,
            ..Material::default()
        });
        let draw =
            MeshDraw::with_material(model, tinted_glass, &stores.materials, &mut stores.shaders);
        let x_at = |frame: usize| -1.1 + SPEED * frame as f32 / unit;
        let placed = |frame: usize| {
            Mat4::from_translation(Vec3::new(x_at(frame), 0.0, 0.1))
                * Mat4::from_scale(Vec3::splat(2.0 * HALF))
        };
        let mut draws = Draws::default();
        bright_plate(&mut draws, bg_square, flat);
        draws.draw_scene();
        stores.scene.set(0, placed(0), &draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for frame in (0..STILL).map(|_| 0).chain(0..=MOVES) {
            stores.scene.set(0, placed(frame), &draw, 1);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        let center_x = SIZE as f32 / 2.0 + x_at(MOVES) * unit;
        let center = pixel_at(&pixels, SIZE, [center_x.round() as u32, SIZE / 2]);
        assert!(
            center[1] + 40 < PLATE[1],
            "moving scene glass model barely showed at center ({center:?} over plate {PLATE:?})"
        );
        let reach = HALF * unit + 3.5;
        let trailing: Vec<[u32; 2]> = (0..SIZE * SIZE)
            .map(|i| [i % SIZE, i / SIZE])
            .filter(|&[x, y]| {
                (x as f32 + 0.5 - center_x).abs() > reach
                    && !close(pixel_at(&pixels, SIZE, [x, y]), PLATE)
            })
            .collect();
        assert!(
            trailing.is_empty(),
            "moving scene glass model at x={center_x:.1} trailed at {trailing:?}"
        );
    }

    // Case 3: Dark tinted pixels adjacent to a bright neutral HDR highlight stay calm after a
    // camera stop instead of flashing upward to the YCoCg box midpoint on narrow chroma clips.
    {
        const MOVES: usize = 8;
        const STOPPED: usize = 16;
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let quad = square(&mut stores.meshes);
        let unit = pixels_a_unit(SIZE);
        let mut draws = Draws::default();
        // Dark neutral backdrop, a bright neutral HDR block on the left (`x <= 0`), and a
        // sub-pixel dark warm trim (`0.5 px` wide, spanning `+0.55..+1.05 px` to the right of the
        // bright edge). Pixel column `x = SIZE / 2` sits next to the bright block: half the
        // Halton offsets hit the dark warm trim and give history warm chroma; the other half miss
        // it, leaving a purely neutral `[0.008, 4.0]` 3x3 box whose midpoint is bright.
        let bg =
            Mat4::from_translation(Vec3::new(0.0, 0.0, -0.02)) * Mat4::from_scale(Vec3::splat(8.0));
        draws.push(quad, flat, bg, Vec4::new(0.008, 0.008, 0.008, 1.0));
        let bright = Mat4::from_translation(Vec3::new(-2.0, 0.0, 0.0))
            * Mat4::from_scale(Vec3::new(4.0, 8.0, 1.0));
        draws.push(quad, flat, bright, Vec4::new(4.0, 4.0, 4.0, 1.0));
        let warm_trim = Mat4::from_translation(Vec3::new(0.8 / unit, 0.0, -0.01))
            * Mat4::from_scale(Vec3::new(0.5 / unit, 8.0, 1.0));
        draws.push(quad, flat, warm_trim, Vec4::new(0.05, 0.01, 0.002, 1.0));
        let step = 0.4 / unit;
        let view_at = |frame: usize| {
            let moved = frame.min(MOVES) as f32 - MOVES as f32;
            seeing_from(Vec3::new(0.0, step * moved, 0.0))
        };
        settle(&mut renderer, &mut stores, viewport, view_at(0), &draws);
        let mut frames = Vec::with_capacity(MOVES + STOPPED + 1);
        for frame in 0..=MOVES + STOPPED {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, view_at(frame), &draws)
            };
            render_without_ui(&mut renderer, data);
            frames.push(frame_pixels(&mut renderer));
        }
        shut_down(renderer);

        // On `s = 1..=14` (before `repeats` locks at `s = 15`), pixels in column `x = SIZE / 2`
        // (adjacent to the bright edge) must stay dark instead of flashing upward toward the
        // bright YCoCg box midpoint.
        let col = SIZE / 2;
        let mut peak_dark = 0u8;
        let mut worst_jump = 0u8;
        for s in 1..=14 {
            let prev = &frames[MOVES + s - 1];
            let cur = &frames[MOVES + s];
            for y in 4..SIZE - 4 {
                let a = pixel_at(prev, SIZE, [col, y]);
                let b = pixel_at(cur, SIZE, [col, y]);
                peak_dark = peak_dark.max(b[0]).max(b[1]).max(b[2]);
                let diff = a[0]
                    .abs_diff(b[0])
                    .max(a[1].abs_diff(b[1]))
                    .max(a[2].abs_diff(b[2]));
                worst_jump = worst_jump.max(diff);
            }
        }
        assert!(
            peak_dark <= 110 && worst_jump <= 20,
            "dark tinted pixels beside bright neutral highlight flashed before repeats locked: \
             peak channel {peak_dark}, worst frame-to-frame jump {worst_jump}"
        );
    }
}
