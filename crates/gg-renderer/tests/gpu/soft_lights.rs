//! Lights of a size in the raster, held to paths traced: penumbrae and highlights.

use std::f32::consts::{FRAC_PI_2, PI};

use gg_core::math::{self, Mat3, Mat4, Quat, Vec3};
use gg_gpu::harness;
use gg_renderer::{
    Antialiasing, Draws, Material, MaterialId, MeshDraw, Projection, RenderData, RenderLight,
    RenderLightKind, Renderer, Viewpoint,
};

use crate::support::*;

/// The frames' side, in pixels.
const SIZE: u32 = 512;
/// The pixels a side of the squares whose light is compared.
const SQUARE: u32 = 8;

fn lamp(position: Vec3, candela: f32, size: f32) -> RenderLight {
    RenderLight {
        kind: RenderLightKind::Point,
        position,
        direction: Vec3::NEG_Y,
        color: Vec3::splat(candela),
        range: Some(30.0),
        shadow_distance: Some(100.0),
        size,
    }
}

/// A sun shining along `direction`, whose disk spans `angle` degrees.
fn sun(direction: Vec3, angle: f32) -> RenderLight {
    RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: direction.normalize(),
        color: Vec3::splat(3.0),
        range: None,
        shadow_distance: Some(100.0),
        size: math::to_radians(angle) / 2.0,
    }
}

fn looking(position: Vec3, at: Vec3, fov: f32) -> Viewpoint {
    let back = (position - at).normalize();
    let right = Vec3::Y.cross(back).normalize();
    let turned = Mat3::from_cols(right, back.cross(right), back);
    Viewpoint {
        position: position.as_dvec3(),
        rotation: Quat::from_mat3(&turned),
        projection: Projection::Perspective { fov, near: 0.05 },
    }
}

/// Adds a box of `size` about `at`, turned `turn` about up, each face `face`.
fn push_box(draws: &mut Draws, face: &MeshDraw, at: Vec3, size: Vec3, turn: f32) {
    let box_turn = Quat::from_rotation_y(turn);
    for (turned, way) in [
        (Quat::IDENTITY, Vec3::Z),
        (Quat::from_rotation_y(PI), Vec3::NEG_Z),
        (Quat::from_rotation_y(FRAC_PI_2), Vec3::X),
        (Quat::from_rotation_y(-FRAC_PI_2), Vec3::NEG_X),
        (Quat::from_rotation_x(-FRAC_PI_2), Vec3::Y),
        (Quat::from_rotation_x(FRAC_PI_2), Vec3::NEG_Y),
    ] {
        let across = (turned * Vec3::X).abs().dot(size);
        let up = (turned * Vec3::Y).abs().dot(size);
        let scale = Vec3::new(across, up, 1.0);
        let at = at + box_turn * (way * (way.abs().dot(size) * 0.5));
        let placed = Mat4::from_scale_rotation_translation(scale, box_turn * turned, at);
        draws.push_draw(placed, face, 0);
    }
}

fn material(stores: &mut Stores, color: Vec3, metal: f32, roughness: f32) -> MaterialId {
    stores.materials.add(&Material {
        base_color: color.extend(1.0),
        workflow: metallic(metal, roughness),
        ..Material::default()
    })
}

/// The view's light by `antialiasing` once its lights' shadows have settled: the mean of 16 frames,
/// or one on lavapipe, where nothing is held to it.
fn raster_light(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewpoint: Viewpoint,
    draws: &Draws,
    antialiasing: Antialiasing,
) -> Vec<Vec3> {
    let lavapipe = renderer.gpu_name().contains("llvmpipe");
    let [before, frames] = if lavapipe { [0, 1] } else { [48, 16] };
    let viewport = filling([SIZE; 2]);
    settle(renderer, stores, viewport, viewpoint, draws);
    let mut render = |renderer: &mut Renderer| {
        let data = RenderData {
            antialiasing,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    };
    for _ in 0..before {
        render(renderer);
    }
    let mut sum = vec![Vec3::ZERO; (SIZE * SIZE) as usize];
    for _ in 0..frames {
        render(renderer);
        for (sum, light) in sum.iter_mut().zip(light_read(renderer)) {
            *sum += light / frames as f32;
        }
    }
    sum
}

/// Each square's mean luminance.
fn squares(light: &[Vec3]) -> Vec<f32> {
    let across = SIZE / SQUARE;
    (0..across * across)
        .map(|i| {
            let at = [i % across, i / across].map(|at| at * SQUARE);
            let pixels = (0..SQUARE * SQUARE)
                .map(|p| light[((at[1] + p / SQUARE) * SIZE + at[0] + p % SQUARE) as usize]);
            pixels.map(luminance).sum::<f32>() / (SQUARE * SQUARE) as f32
        })
        .collect()
}

/// Writes `raster`, `traced` and what they differ by, eightfold, red where the raster is brighter
/// and blue where it's darker.
fn write(name: &str, raster: &[Vec3], traced: &[Vec3]) {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("soft_lights");
    std::fs::create_dir_all(&dir).expect("a folder for the images");
    let apart: Vec<Vec3> = (raster.iter().zip(traced))
        .map(|(raster, traced)| {
            let off = (luminance(*raster) - luminance(*traced)) * 8.0;
            Vec3::new(off.max(0.0), 0.0, (-off).max(0.0))
        })
        .collect();
    for (kind, light) in [("raster", raster), ("traced", traced), ("apart", &apart)] {
        let bytes: Vec<u8> = light
            .iter()
            .flat_map(|c| [encoded(c.x), encoded(c.y), encoded(c.z), 255])
            .collect();
        write_png(&dir.join(format!("{name}_{kind}.png")), SIZE, SIZE, &bytes);
    }
}

/// The value `share` of the way through `sorted`.
fn at_share(sorted: &[f32], share: f32) -> f32 {
    sorted[((sorted.len() - 1) as f32 * share) as usize]
}

/// How far a frame's shadows are from paths', in shares of the light that paths find with nothing
/// shading.
struct Apart {
    /// In penumbrae, whose squares see 2 to 98% of the light: the mean, with its sign, and each
    /// square's size, sorted.
    mean: f32,
    soft: Vec<f32>,
    /// In the open and in full shadow, each square's size, sorted.
    whole: Vec<f32>,
}

impl Apart {
    fn new(raster: &[Vec3], traced: &[Vec3], unshaded: &[Vec3]) -> Self {
        let [raster, traced, unshaded] = [raster, traced, unshaded].map(squares);
        let (mut soft, mut whole) = (Vec::new(), Vec::new());
        for ((raster, traced), unshaded) in raster.iter().zip(&traced).zip(&unshaded) {
            if *unshaded <= 0.0 {
                continue;
            }
            let apart = (raster - traced) / unshaded;
            if (0.02..0.98).contains(&(traced / unshaded)) {
                soft.push(apart);
            } else {
                whole.push(apart.abs());
            }
        }
        let mean = soft.iter().sum::<f32>() / soft.len() as f32;
        soft.iter_mut().for_each(|apart| *apart = apart.abs());
        soft.sort_by(f32::total_cmp);
        whole.sort_by(f32::total_cmp);
        Self { mean, soft, whole }
    }

    /// Checks that `name`'s penumbrae are as light as paths' on the whole and square by square,
    /// and the rest too.
    fn check(&self, name: &str) {
        let [typical, high, most] = [0.5, 0.9, 1.0].map(|share| at_share(&self.soft, share));
        let rest = at_share(&self.whole, 0.95);
        eprintln!(
            "{name}: {} squares of penumbrae off by {:+.4} on the whole, {typical:.4} typically, \
             {high:.4} in nine of ten, {most:.4} at most; the rest by {rest:.4} in 19 of 20",
            self.soft.len(),
            self.mean
        );
        assert!(self.soft.len() > 40, "{name} shows no penumbrae");
        assert!(
            self.mean.abs() < 0.03 && typical < 0.025 && high < 0.08 && most < 0.2 && rest < 0.02,
            "{name}'s shadows aren't the paths'"
        );
    }
}

/// A lamp's penumbrae match paths traced to its sphere, from 5 to 20 cm.
///
/// A pole, a ledge out of a wall and a block shade a floor and the wall, turned so that their edges
/// cross the texels of the lamp's tiles. Paths over the same room without them tell how much of the
/// lamp each square sees.
///
/// On lavapipe it draws only the raster, under validation: the paths take minutes there.
pub(crate) fn a_lamps_penumbrae_match_paths() {
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = material(&mut stores, Vec3::splat(0.8), 0.0, 1.0);
    let face = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let room = |draws: &mut Draws| {
        let boxes = [
            (Vec3::new(0.0, -0.1, 0.0), Vec3::new(6.0, 0.2, 6.0)),
            (Vec3::new(0.0, 1.5, -1.6), Vec3::new(6.0, 3.0, 0.2)),
        ];
        for (at, size) in boxes {
            push_box(draws, &face, at, size, 0.0);
        }
    };
    let (mut bare, mut draws) = (Draws::default(), Draws::default());
    room(&mut bare);
    room(&mut draws);
    for (at, size, turn) in [
        (Vec3::new(0.6, 0.6, 0.0), Vec3::new(0.08, 1.2, 0.08), 0.3),
        (Vec3::new(-0.8, 1.0, -1.2), Vec3::new(1.2, 0.06, 0.6), 0.2),
        (Vec3::new(-0.6, 0.2, 0.5), Vec3::new(0.4, 0.4, 0.4), 0.5),
    ] {
        push_box(&mut draws, &face, at, size, turn);
    }
    for (name, position, at, fov) in [
        (
            "room",
            Vec3::new(0.3, 2.2, 3.4),
            Vec3::new(0.0, 0.5, -0.4),
            1.0,
        ),
        ("floor", Vec3::new(0.0, 3.6, 0.6), Vec3::ZERO, 0.8),
    ] {
        let viewpoint = looking(position, at, fov);
        let viewport = filling([SIZE; 2]);
        for radius in [0.05, 0.2] {
            stores.lights = vec![lamp(Vec3::new(-0.1, 2.3, 0.3), 9.0, radius)];
            let raster = raster_light(
                &mut renderer,
                &mut stores,
                viewpoint,
                &draws,
                Antialiasing::Taa,
            );
            if renderer.gpu_name().contains("llvmpipe") {
                continue;
            }
            let mut traced = |draws: &Draws, paths: u32| {
                let view = (viewport, viewpoint, draws);
                traced_light(&mut renderer, &mut stores, view, paths, 0)
            };
            let (whole, traced) = (traced(&bare, 64), traced(&draws, 256));
            let name = format!("{name}_{radius}");
            write(&name, &raster, &traced);
            Apart::new(&raster, &traced, &whole).check(&name);
        }
    }
    if renderer.gpu_name().contains("llvmpipe") {
        harness::skip("traced comparison takes too many paths on lavapipe");
    }
    shut_down(renderer);
}
/// A sun's penumbrae match paths traced to its disk, for the real sun's 0.53 degrees and for 5.
///
/// The first view sees the shadows of a pole, a slab on it and a block from above. The second looks
/// along a wall's shadow from 2 to 30 m ahead, across the cascades' borders.
///
/// On lavapipe it draws only the raster, under validation: the paths take minutes there.
pub(crate) fn a_suns_penumbrae_match_paths() {
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = material(&mut stores, Vec3::splat(0.8), 0.0, 1.0);
    let face = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let ground = (Vec3::new(0.0, -0.1, 0.0), Vec3::new(80.0, 0.2, 80.0), 0.0);
    let yard = [
        (Vec3::new(-0.8, 1.5, 0.0), Vec3::new(0.2, 3.0, 0.2), 0.3),
        (Vec3::new(-0.8, 3.1, 0.0), Vec3::new(1.4, 0.1, 1.0), 0.2),
        (Vec3::new(1.0, 0.4, 0.8), Vec3::new(0.8, 0.8, 0.8), 0.5),
    ];
    let wall = [(
        Vec3::new(-3.0, 1.25, -16.0),
        Vec3::new(0.3, 2.5, 28.0),
        0.05,
    )];
    for (name, boxes, position, at, fov) in [
        (
            "yard",
            &yard[..],
            Vec3::new(1.0, 4.5, 5.0),
            Vec3::new(0.7, 0.3, 0.0),
            0.9,
        ),
        (
            "wall",
            &wall[..],
            Vec3::new(0.0, 1.7, 0.0),
            Vec3::new(-0.8, 0.6, -8.0),
            1.0,
        ),
    ] {
        let viewpoint = looking(position, at, fov);
        let viewport = filling([SIZE; 2]);
        let (mut bare, mut draws) = (Draws::default(), Draws::default());
        push_box(&mut bare, &face, ground.0, ground.1, ground.2);
        push_box(&mut draws, &face, ground.0, ground.1, ground.2);
        for &(at, size, turn) in boxes {
            push_box(&mut draws, &face, at, size, turn);
        }
        for angle in [0.53, 5.0] {
            stores.lights = vec![sun(Vec3::new(1.0, -1.3, 0.35), angle)];
            let raster = raster_light(
                &mut renderer,
                &mut stores,
                viewpoint,
                &draws,
                Antialiasing::Taa,
            );
            if renderer.gpu_name().contains("llvmpipe") {
                continue;
            }
            let mut traced = |draws: &Draws, paths: u32| {
                let view = (viewport, viewpoint, draws);
                traced_light(&mut renderer, &mut stores, view, paths, 0)
            };
            let (whole, traced) = (traced(&bare, 64), traced(&draws, 256));
            let name = format!("{name}_{angle}");
            write(&name, &raster, &traced);
            Apart::new(&raster, &traced, &whole).check(&name);
        }
    }
    if renderer.gpu_name().contains("llvmpipe") {
        harness::skip("traced comparison takes too many paths on lavapipe");
    }
    shut_down(renderer);
}

/// A lamp's highlights match paths traced to its sphere, on a floor of metal and of a dielectric of
/// three roughnesses, and its light does on a wall whose plane the sphere straddles.
///
/// It draws without antialiasing: TAA dims what's a hundred times white (docs/DEFECTS.md).
///
/// On lavapipe it draws only the raster, under validation: the paths take minutes there.
pub(crate) fn a_lamps_highlights_match_paths() {
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let viewpoint = looking(Vec3::new(0.0, 1.1, 2.6), Vec3::new(0.0, 0.0, -0.5), 1.1);
    let gold = Vec3::new(0.9, 0.7, 0.3);
    for (name, metal, color) in [("gold", 1.0, gold), ("plastic", 0.0, gold * 0.2)] {
        for roughness in [0.1, 0.25, 0.5] {
            let floor = material(&mut stores, color, metal, roughness);
            let floor =
                MeshDraw::with_material(square, floor, &stores.materials, &mut stores.shaders);
            let mut draws = Draws::default();
            draws.push_draw(facing_up(8.0, Vec3::ZERO), &floor, 0);
            // Its plane passes 5 cm off the lamp's middle.
            let wall = Mat4::from_scale_rotation_translation(
                Vec3::new(3.0, 3.0, 1.0),
                Quat::from_rotation_y(FRAC_PI_2),
                Vec3::new(-1.05, 1.5, -3.0),
            );
            draws.push_draw(wall, &floor, 0);
            for radius in [0.05, 0.3] {
                stores.lights = vec![lamp(Vec3::new(-1.0, 1.2, -0.8), 3.0, radius)];
                let raster = raster_light(
                    &mut renderer,
                    &mut stores,
                    viewpoint,
                    &draws,
                    Antialiasing::None,
                );
                if renderer.gpu_name().contains("llvmpipe") {
                    continue;
                }
                let view = (filling([SIZE; 2]), viewpoint, &draws);
                let traced = traced_light(&mut renderer, &mut stores, view, 256, 0);
                let name = format!("{name}_{roughness}_{radius}");
                write(&name, &raster, &traced);
                // Off the sky, which paths that end at what they hit first don't show.
                let sky: Vec<Vec3> = (traced.iter())
                    .map(|light| Vec3::splat(f32::from(luminance(*light) <= 0.0)))
                    .collect();
                let (raster, traced, sky) = (squares(&raster), squares(&traced), squares(&sky));
                let mean = traced.iter().sum::<f32>() / traced.len() as f32;
                let seen: Vec<(f32, f32)> = (raster.iter().copied().zip(traced).zip(sky))
                    .filter_map(|(light, sky)| (sky == 0.0).then_some(light))
                    .collect();
                let mut apart: Vec<f32> = seen
                    .iter()
                    .map(|(raster, traced)| (raster - traced).abs() / (traced + 0.01 * mean))
                    .collect();
                apart.sort_by(f32::total_cmp);
                let [typical, high, most] = [0.5, 0.9, 0.99].map(|share| at_share(&apart, share));
                let [raster, traced]: [f32; 2] = [
                    seen.iter().map(|seen| seen.0).sum(),
                    seen.iter().map(|seen| seen.1).sum(),
                ];
                let [peak, traced_peak] = [
                    seen.iter().map(|seen| seen.0).fold(0.0, f32::max),
                    seen.iter().map(|seen| seen.1).fold(0.0, f32::max),
                ];
                eprintln!(
                    "{name}: squares off by {typical:.4} typically, {high:.4} in nine of ten, {most:.4} in \
                     99 of 100; {:.4} of the paths' light, {:.4} of their peak",
                    raster / traced,
                    peak / traced_peak
                );
                assert!(
                    typical < 0.005
                        && high < 0.02
                        && (raster / traced - 1.0).abs() < 0.01
                        && (peak / traced_peak - 1.0).abs() < 0.03,
                    "{name}'s highlight isn't the paths'"
                );
            }
        }
    }
    if renderer.gpu_name().contains("llvmpipe") {
        harness::skip("traced comparison takes too many paths on lavapipe");
    }
    shut_down(renderer);
}
