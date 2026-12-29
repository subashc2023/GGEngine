//! GPU regression tests for rebuilt DDGI bounce lighting.

use std::f32::consts::{FRAC_PI_2, PI, SQRT_2};
use std::sync::atomic::Ordering;

use gg_core::math::{self, DVec3, Mat3, Mat4, Quat, Vec2, Vec3, Vec4};
use gg_gpu::harness;
use gg_renderer::{
    AlphaMode, AmbientOcclusion, AutoExposure, Births, BounceLight, Bursts, Channel, Draws,
    Emission, EmitterShape, Fog, Map, Material, MeshDraw, Mipmaps, Particles, Projection,
    Reflections, RenderData, RenderLight, RenderLightKind, Renderer, Sampled, Settings, SkyImage,
    Texels, Tracing, Translucency, ViewMode, Viewpoint, Viewport, Volume, Wrap,
};

use crate::cycles::{Finish, draw_triangles, flat};
use crate::support::*;

/// Upper frame cap for settling bounce light in GPU regression tests.
const MAX_SETTLE_FRAMES: u32 = 120;

/// Creates a bounce-light-enabled renderer matching [`WALKED`].
fn bounce_renderer(width: u32, height: u32) -> Option<Renderer> {
    let tracing = if WALKED.load(Ordering::Relaxed) {
        Tracing::Walked
    } else {
        Tracing::Queried
    };
    bounce_renderer_with(width, height, tracing, false)
}

/// Creates a bounce-light-enabled renderer using an explicit [`Tracing`] mode.
/// `gathers`: whether it gathers the view's light too (`Settings::gathers_light`).
pub(crate) fn bounce_renderer_with(
    width: u32,
    height: u32,
    tracing: Tracing,
    gathers: bool,
) -> Option<Renderer> {
    let settings = Settings {
        tracing,
        bounce_light: true,
        gathers_light: gathers,
        ..settings(None)
    };
    match Renderer::headless_on(&harness::instance(), &settings, width, height) {
        Ok(renderer) => Some(renderer),
        Err(error) => {
            assert_eq!(error.code(), gg_gpu::codes::GPU_NO_RAY_QUERY, "{error:#}");
            harness::skip(format!("no ray queries: {error}"));
            None
        }
    }
}

/// Renders until `renderer.bounce_light_settling()` clears, returning frames used and HDR light.
fn settle_bounce(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    light: BounceLight,
    view_mode: Option<ViewMode<'static>>,
    max_frames: u32,
) -> (u32, Vec<Vec3>) {
    settle_bounce_at(
        renderer,
        stores,
        view,
        DVec3::ZERO,
        light,
        view_mode,
        1.0,
        max_frames,
    )
}

/// Renders at `origin` and `exposure` until bounce light settles or panics past `max_frames`.
#[expect(
    clippy::too_many_arguments,
    reason = "test helper mirrors RenderData fields explicitly"
)]
fn settle_bounce_at(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    origin: DVec3,
    light: BounceLight,
    view_mode: Option<ViewMode<'static>>,
    exposure: f32,
    max_frames: u32,
) -> (u32, Vec<Vec3>) {
    let (viewport, viewpoint, draws) = view;
    renderer.read_light(true);
    let mut saw_settling = false;
    for frame in 1..=max_frames {
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            exposure,
            origin,
            bounce_light: Some(light),
            view_mode,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        if renderer.bounce_light_settling() {
            saw_settling = true;
        } else if frame >= 2 {
            return (frame, light_read(renderer));
        }
    }
    panic!(
        "bounce light still settling after {max_frames} frames (saw_settling={saw_settling}, \
         spacing={})",
        light.spacing
    );
}

/// Settles bounce light as [`settle_bounce_at`] does, or on lavapipe draws `few` frames instead.
///
/// The light settles in 43 to 50 frames. Where it bounces on, 24 leave it within 10% of that. Where
/// nothing bounces it, it's whole after 10.
fn nearly_settle_bounce(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    light: BounceLight,
    view_mode: Option<ViewMode<'static>>,
    exposure: f32,
    few: u32,
) -> (u32, Vec<Vec3>) {
    if on_lavapipe() {
        let shown = render_bounce_frames(renderer, stores, view, light, view_mode, exposure, few);
        return (few, shown);
    }
    settle_bounce_at(
        renderer,
        stores,
        view,
        DVec3::ZERO,
        light,
        view_mode,
        exposure,
        MAX_SETTLE_FRAMES,
    )
}

/// Renders a fixed count of bounce-lit frames and returns the final linear HDR light.
fn render_bounce_frames(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    light: BounceLight,
    view_mode: Option<ViewMode<'static>>,
    exposure: f32,
    frames: u32,
) -> Vec<Vec3> {
    let (viewport, viewpoint, draws) = view;
    renderer.read_light(true);
    for _ in 0..frames {
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            exposure,
            bounce_light: Some(light),
            view_mode,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    }
    light_read(renderer)
}

/// Asserts every pixel in `light` is finite and non-negative.
fn assert_all_finite(light: &[Vec3], label: &str) {
    assert!(!light.is_empty(), "{label}: no pixels");
    for (i, pixel) in light.iter().enumerate() {
        assert!(
            pixel.is_finite(),
            "{label}: non-finite pixel at {i}: {pixel:?}"
        );
        assert!(
            pixel.min_element() >= 0.0,
            "{label}: negative pixel at {i}: {pixel:?}"
        );
    }
}

/// Converts a linear channel in `[0, 1]` to 8-bit sRGB levels in `[0, 255]`.
fn srgb_level(linear: f32) -> f32 {
    math::linear_to_srgb(linear.clamp(0.0, 1.0)) * 255.0
}

/// Returns `(mean, p99, max)` max-channel sRGB deltas between two linear HDR frames.
fn srgb_delta_stats(a: &[Vec3], b: &[Vec3]) -> (f32, f32, f32) {
    assert_eq!(a.len(), b.len(), "frames of matching size");
    let mut deltas: Vec<f32> = a
        .iter()
        .zip(b)
        .map(|(x, y)| {
            assert!(x.is_finite() && y.is_finite(), "invalid light: {x} and {y}");
            let dr = (srgb_level(x.x) - srgb_level(y.x)).abs();
            let dg = (srgb_level(x.y) - srgb_level(y.y)).abs();
            let db = (srgb_level(x.z) - srgb_level(y.z)).abs();
            dr.max(dg).max(db)
        })
        .collect();
    deltas.sort_by(f32::total_cmp);
    let max = *deltas.last().expect("at least one pixel");
    let mean = deltas.iter().sum::<f32>() / deltas.len() as f32;
    let p99 = deltas[deltas.len() * 99 / 100];
    (mean, p99, max)
}

/// Builds a look-at perspective [`Viewpoint`] with vertical FOV in degrees.
fn look_at(eye: Vec3, toward: Vec3, fov_deg: f32, near: f32) -> Viewpoint {
    let forward = (toward - eye).normalize();
    let right = forward.cross(Vec3::Y).normalize();
    let up = right.cross(forward);
    Viewpoint {
        position: eye.as_dvec3(),
        rotation: Quat::from_mat3(&Mat3::from_cols(right, up, -forward)),
        projection: Projection::Perspective {
            fov: math::to_radians(fov_deg),
            near,
        },
    }
}

/// Returns an unlit part-ID material encoded in red as `(part + 1) / 64`.
fn part_material(part: usize) -> Material {
    Material {
        base_color: Vec4::new((part + 1) as f32 / 64.0, 0.0, 0.0, 1.0),
        unlit: true,
        double_sided: true,
        ..Material::default()
    }
}

/// Identifies interior pixels for each part drawn with [`part_material`], eroding borders by 2 px.
fn parts_inside(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
) -> Vec<i32> {
    let (viewport, viewpoint, parts) = view;
    renderer.read_light(true);
    let data = RenderData {
        clear_color: [0.0, 0.0, 0.0, 1.0],
        ..stores.data(viewport, viewpoint, parts)
    };
    render_without_ui(renderer, data);
    let part_of: Vec<i32> = light_read(renderer)
        .iter()
        .map(|shown| (shown.x * 64.0).round() as i32 - 1)
        .collect();
    let [width, height] = viewport.size.map(|side| side as i32);
    (0..part_of.len())
        .map(|i| {
            let [x, y] = [i as i32 % width, i as i32 / width];
            let alike = [(-2, 0), (2, 0), (0, -2), (0, 2)].iter().all(|(dx, dy)| {
                let [nx, ny] = [x + dx, y + dy];
                (0..width).contains(&nx)
                    && (0..height).contains(&ny)
                    && part_of[(ny * width + nx) as usize] == part_of[i]
            });
            if alike { part_of[i] } else { -1 }
        })
        .collect()
}

/// Computes the mean linear RGB and pixel count over all pixels matching `parts`.
fn mean_over(light: &[Vec3], inside: &[i32], parts: &[i32]) -> (Vec3, usize) {
    assert_eq!(light.len(), inside.len(), "one part ID per pixel");
    let mut sum = Vec3::ZERO;
    let mut count = 0usize;
    for (pixel, part) in light.iter().zip(inside) {
        if parts.contains(part) {
            sum += *pixel;
            count += 1;
        }
    }
    (sum / count.max(1) as f32, count)
}

/// Measures relative directional curvature (high-pass banding amplitude) on interior pixels of
/// `parts` at half-period `stride` pixels.
///
/// For a smooth gradient, `L(p) - 0.5 * (L(p - s) + L(p + s))` is near zero; probe-grid plateaus
/// and cliffs oscillate strongly at half a probe cell's screen span. Returns `(rel_rms, samples)`.
fn wall_banding_rms(
    light: &[Vec3],
    inside: &[i32],
    size: [u32; 2],
    parts: &[i32],
    stride: i32,
) -> (f32, usize) {
    let [width, height] = size.map(|side| side as i32);
    let mut mean_sum = 0.0f64;
    let mut sq_sum = 0.0f64;
    let mut samples = 0usize;
    for y in stride..height - stride {
        for x in stride..width - stride {
            let idx = (y * width + x) as usize;
            if !parts.contains(&inside[idx]) {
                continue;
            }
            let c = luminance(light[idx]);
            for (dx, dy) in [(stride, 0), (0, stride)] {
                let a_idx = ((y - dy) * width + (x - dx)) as usize;
                let b_idx = ((y + dy) * width + (x + dx)) as usize;
                if !parts.contains(&inside[a_idx]) || !parts.contains(&inside[b_idx]) {
                    continue;
                }
                let diff = f64::from(c)
                    - 0.5
                        * (f64::from(luminance(light[a_idx])) + f64::from(luminance(light[b_idx])));
                sq_sum += diff * diff;
                mean_sum += f64::from(c);
                samples += 1;
            }
        }
    }
    if samples == 0 {
        return (0.0, 0);
    }
    let mean = mean_sum / samples as f64;
    let rms = (sq_sum / samples as f64).sqrt();
    ((rms / mean.max(1e-6)) as f32, samples)
}

/// Returns the 6 outward-facing CCW quads of an axis-aligned solid box from `min` to `max`.
fn box_quads(min: Vec3, max: Vec3) -> [[Vec3; 4]; 6] {
    let p000 = Vec3::new(min.x, min.y, min.z);
    let p100 = Vec3::new(max.x, min.y, min.z);
    let p110 = Vec3::new(max.x, max.y, min.z);
    let p010 = Vec3::new(min.x, max.y, min.z);
    let p001 = Vec3::new(min.x, min.y, max.z);
    let p101 = Vec3::new(max.x, min.y, max.z);
    let p111 = Vec3::new(max.x, max.y, max.z);
    let p011 = Vec3::new(min.x, max.y, max.z);
    [
        [p001, p101, p111, p011], // +Z
        [p100, p000, p010, p110], // -Z
        [p101, p100, p110, p111], // +X
        [p000, p001, p011, p010], // -X
        [p011, p111, p110, p010], // +Y
        [p000, p100, p101, p001], // -Y
    ]
}

/// Pushes an axis-aligned closed box into `draws` (and optionally a part-ID pass).
fn push_box(
    stores: &mut Stores,
    draws: &mut Draws,
    part: Option<(&mut Draws, usize)>,
    name: &str,
    bounds: [Vec3; 2],
    material: &Material,
) {
    let quads = box_quads(bounds[0], bounds[1]);
    let unit_uv = [
        Vec2::new(0.0, 1.0),
        Vec2::new(1.0, 1.0),
        Vec2::new(1.0, 0.0),
        Vec2::new(0.0, 0.0),
    ];
    let vertices = flat(quads.iter().map(|q| (q, &unit_uv)));
    draw_triangles(stores, draws, name, &vertices, material);
    if let Some((parts, part_id)) = part {
        draw_triangles(stores, parts, name, &vertices, &part_material(part_id));
    }
}

/// Minimal parser for the plain Cornell box text files (`cornell_box.txt`, `cornell_box_lights.txt`).
struct SimpleBox {
    size: [u32; 2],
    camera: (Vec3, Vec3, f32),
    materials: Vec<(String, Finish)>,
    quads: Vec<(String, [Vec3; 4])>,
    lights: Vec<RenderLight>,
}

impl SimpleBox {
    fn read(text: &str) -> Self {
        let mut size = None;
        let mut camera = None;
        let mut materials = Vec::new();
        let mut quads = Vec::new();
        let mut lights = Vec::new();
        let nums = |words: &[&str]| -> Vec<f32> {
            words
                .iter()
                .map(|w| w.parse().expect("a numeric token"))
                .collect()
        };
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let words: Vec<&str> = line.split_whitespace().collect();
            let Some((&kind, rest)) = words.split_first() else {
                continue;
            };
            match kind {
                "size" => {
                    size = Some([
                        rest[0].parse().expect("width"),
                        rest[1].parse().expect("height"),
                    ]);
                }
                "camera" => {
                    let v = nums(rest);
                    camera = Some((Vec3::from_slice(&v[0..3]), Vec3::from_slice(&v[3..6]), v[6]));
                }
                "material" => {
                    let v = nums(&rest[1..]);
                    materials.push((
                        rest[0].to_owned(),
                        Finish::Matte {
                            reflectance: Vec3::from_slice(&v[0..3]),
                            emission: Vec3::from_slice(&v[3..6]),
                        },
                    ));
                }
                "quad" => {
                    let v = nums(&rest[1..]);
                    assert_eq!(v.len(), 12, "plain Cornell quad");
                    let corners = std::array::from_fn(|i| Vec3::from_slice(&v[3 * i..3 * i + 3]));
                    quads.push((rest[0].to_owned(), corners));
                }
                "point" | "sun" => {
                    let v = nums(rest);
                    let at = Vec3::from_slice(&v[0..3]);
                    let color = Vec3::from_slice(&v[3..6]);
                    let is_point = kind == "point";
                    lights.push(RenderLight {
                        kind: if is_point {
                            RenderLightKind::Point
                        } else {
                            RenderLightKind::Directional
                        },
                        position: if is_point { at } else { Vec3::ZERO },
                        direction: if is_point {
                            Vec3::NEG_Y
                        } else {
                            at.normalize()
                        },
                        color,
                        range: None,
                        shadow_distance: None,
                        size: 0.0,
                    });
                }
                other => panic!("unexpected Cornell box directive: {other}"),
            }
        }
        Self {
            size: size.expect("box size"),
            camera: camera.expect("box camera"),
            materials,
            quads,
            lights,
        }
    }

    fn viewpoint(&self) -> Viewpoint {
        let (eye, toward, fov) = self.camera;
        look_at(eye, toward, fov, 0.01)
    }

    fn draws(&self, stores: &mut Stores) -> Draws {
        let mut draws = Draws::default();
        let zero_uv = [Vec2::ZERO; 4];
        for (name, finish) in &self.materials {
            let matching = self.quads.iter().filter(|(mat, _)| mat == name);
            let vertices = flat(matching.map(|(_, corners)| (corners, &zero_uv)));
            if vertices.is_empty() {
                continue;
            }
            draw_triangles(stores, &mut draws, name, &vertices, &finish.material());
        }
        draws
    }

    fn parts_drawn(&self, stores: &mut Stores) -> Draws {
        let mut draws = Draws::default();
        let zero_uv = [Vec2::ZERO; 4];
        for (i, (name, corners)) in self.quads.iter().enumerate() {
            let vertices = flat(std::iter::once((corners, &zero_uv)));
            draw_triangles(stores, &mut draws, name, &vertices, &part_material(i));
        }
        draws
    }
}

/// Verifies Cornell box indirect color bleed, energy vs path tracing, leak freedom, and view modes.
///
/// Renders `cornell_box_lights.txt` with `Channel::BounceLight`, compares per-surface indirect
/// energy against `traced_light(128, 8) - traced_light(128, 0)`, checks red/green color bleed on
/// the white blocks, checks an exterior shadowed card outside the sealed back wall for zero light
/// leaks, verifies `ViewMode::Image("bounce light irradiance")` renders cleanly, and verifies
/// `ViewMode::PathTraced` with `bounce_light: Some(...)` reports `bounce_light_settling() == false`.
pub(crate) fn bounce_light_cornell_box_color_bleed_and_energy() {
    cornell_box_bleeds(false);
}

/// The light gathered by the view's own rays is within 8% of the paths' on each of the box's
/// surfaces, where the probes' alone is within 20%. [`GATHERS`] frames after the probes settle, it's
/// 3.6% off at worst on an M5 Max. As they settle it's further off, because the first rays found probes
/// that were still dark.
pub(crate) fn gathered_bounce_light_in_the_cornell_box_matches_paths() {
    cornell_box_bleeds(true);
}

/// The frames that light gathered by the view's own rays takes, once the probes settle, to leave
/// behind what it found before: a pixel's 5 rays.
const GATHERS: u32 = 20;

/// Holds the box until its pixels' means are long, then turns its lamps down to a fifth: 80 frames
/// on, the light gathered is a fifth of what it was. Their means alone would leave 0.7 of it. Gives the
/// lamps as they were, and leaves them down. On lavapipe, whose 200 frames take minutes, it does nothing.
fn follows_dimmed_lamps(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    light: BounceLight,
) -> Vec<RenderLight> {
    let shows = Some(ViewMode::Shading(Channel::BounceLight));
    let lights = stores.lights.clone();
    if renderer.gpu_name().contains("llvmpipe") {
        return lights;
    }
    let held = render_bounce_frames(renderer, stores, view, light, shows, 1.0, 120);
    for light in &mut stores.lights {
        light.color *= 0.2;
    }
    let dimmed = render_bounce_frames(renderer, stores, view, light, shows, 1.0, 80);
    let sum = |light: &[Vec3]| luminance(light.iter().copied().sum());
    let left = sum(&dimmed) / sum(&held);
    println!("  a fifth of the lamps' light leaves {left:.3} of the light gathered");
    assert!((left - 0.2).abs() < 0.03, "{left:.3} of the light is left");
    // In a view of another size, it starts over.
    let (viewport, viewpoint, draws) = view;
    let smaller = Viewport {
        size: viewport.size.map(|side| side / 2),
        ..viewport
    };
    let view = (smaller, viewpoint, draws);
    render_bounce_frames(renderer, stores, view, light, shows, 1.0, 1);
    lights
}

/// The box's walls have no thickness, and probes stand just outside them. Along the red wall's joint with the
/// ceiling, over a cell and a half of theirs, the ceiling 1.5 mm from the wall is as light as 15 mm from it,
/// within a tenth. When those probes lit it too, their dark showed in a border that went in and out once a
/// probe.
fn joints_take_no_light_from_outside(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    draws: &Draws,
    light: BounceLight,
) {
    const FOV: f32 = 25.0;
    let eye = Vec3::new(0.42, 0.40, 0.33);
    let viewpoint = look_at(eye, Vec3::new(0.55, 0.5488, 0.33), FOV, 0.01);
    let view = (viewport, viewpoint, draws);
    let shows = Some(ViewMode::Shading(Channel::BounceLight));
    let shown = render_bounce_frames(renderer, stores, view, light, shows, 1.0, 1);
    let [width, height] = viewport.size.map(|side| side as f32);
    let ceiling = |off: f32, z: f32| {
        let place = Vec3::new(0.556 - off, 0.5488, z);
        let seen = viewpoint.rotation.inverse() * (place - eye);
        let across = 0.5 * height / math::libm::tanf(0.5 * math::to_radians(FOV)) / -seen.z;
        let [x, y] = [
            0.5 * width + seen.x * across,
            0.5 * height - seen.y * across,
        ];
        luminance(shown[y as usize * width as usize + x as usize])
    };
    let shares: Vec<f32> = (0..=30)
        .map(|i| 0.285 + 0.003 * i as f32)
        .map(|z| ceiling(0.0015, z) / ceiling(0.015, z))
        .collect();
    println!("cornell joint: the ceiling by the red wall over that away from it: {shares:.3?}");
    assert!(
        shares.iter().all(|share| (0.9..1.1).contains(share)),
        "light from outside the box shows along its joint: {shares:.3?}"
    );
}

fn cornell_box_bleeds(gathers: bool) {
    let scene = SimpleBox::read(include_str!("../references/cornell_box_lights.txt"));
    let [width, height] = scene.size;
    let tracing = if WALKED.load(Ordering::Relaxed) {
        Tracing::Walked
    } else {
        Tracing::Queried
    };
    let Some(mut renderer) = bounce_renderer_with(width, height, tracing, gathers) else {
        return;
    };
    let most_err = if gathers { 0.08 } else { 0.20 };
    let mut stores = Stores {
        lights: scene.lights.clone(),
        ..Stores::default()
    };
    let mut draws = scene.draws(&mut stores);
    let parts = scene.parts_drawn(&mut stores);
    // Sealed dark exterior compartment behind the back wall (z = 0.5592) to verify no light leak
    // escapes through the box walls.
    let dark_room_mat = Material {
        base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        double_sided: false,
        ..Material::default()
    };
    // Build a small sealed dark chamber outside the back wall (z in [0.62, 0.92]).
    let chamber_quads = [
        // Floor (+Y)
        [
            Vec3::new(0.10, 0.05, 0.92),
            Vec3::new(0.45, 0.05, 0.92),
            Vec3::new(0.45, 0.05, 0.62),
            Vec3::new(0.10, 0.05, 0.62),
        ],
        // Ceiling (-Y)
        [
            Vec3::new(0.10, 0.45, 0.62),
            Vec3::new(0.45, 0.45, 0.62),
            Vec3::new(0.45, 0.45, 0.92),
            Vec3::new(0.10, 0.45, 0.92),
        ],
        // Front inner wall near Cornell back wall (+Z)
        [
            Vec3::new(0.10, 0.05, 0.62),
            Vec3::new(0.45, 0.05, 0.62),
            Vec3::new(0.45, 0.45, 0.62),
            Vec3::new(0.10, 0.45, 0.62),
        ],
        // Far inner wall (-Z)
        [
            Vec3::new(0.45, 0.05, 0.92),
            Vec3::new(0.10, 0.05, 0.92),
            Vec3::new(0.10, 0.45, 0.92),
            Vec3::new(0.45, 0.45, 0.92),
        ],
        // Left inner wall (+X)
        [
            Vec3::new(0.10, 0.05, 0.92),
            Vec3::new(0.10, 0.05, 0.62),
            Vec3::new(0.10, 0.45, 0.62),
            Vec3::new(0.10, 0.45, 0.92),
        ],
        // Right inner wall (-X)
        [
            Vec3::new(0.45, 0.05, 0.62),
            Vec3::new(0.45, 0.05, 0.92),
            Vec3::new(0.45, 0.45, 0.92),
            Vec3::new(0.45, 0.45, 0.62),
        ],
    ];
    let zero_uv = [Vec2::ZERO; 4];
    let chamber_verts = flat(chamber_quads.iter().map(|q| (q, &zero_uv)));
    draw_triangles(
        &mut stores,
        &mut draws,
        "sealed exterior chamber",
        &chamber_verts,
        &dark_room_mat,
    );

    let (viewport, viewpoint) = (filling(scene.size), scene.viewpoint());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);

    let light = BounceLight { spacing: 0.0625 };
    let view = (viewport, viewpoint, &draws);
    let shows = Some(ViewMode::Shading(Channel::BounceLight));
    let (settle_frames, mut bounced) = settle_bounce(
        &mut renderer,
        &mut stores,
        view,
        light,
        shows,
        MAX_SETTLE_FRAMES,
    );
    if gathers {
        bounced =
            render_bounce_frames(&mut renderer, &mut stores, view, light, shows, 1.0, GATHERS);
    }
    assert_all_finite(&bounced, "cornell bounce");

    // Sample the tall block's red-facing side (quad 18) and short block's green-facing side
    // (quad 15) while the settled probe volume is still warm (before `PathTraced` forgets it).
    let red_side_view = look_at(
        Vec3::new(0.52, 0.22, -0.15),
        Vec3::new(0.42, 0.16, 0.34),
        45.0,
        0.01,
    );
    let red_side_img = render_bounce_frames(
        &mut renderer,
        &mut stores,
        (viewport, red_side_view, &draws),
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        1.0,
        1,
    );
    let green_side_view = look_at(
        Vec3::new(0.03, 0.16, -0.25),
        Vec3::new(0.11, 0.08, 0.16),
        45.0,
        0.01,
    );
    let green_side_img = render_bounce_frames(
        &mut renderer,
        &mut stores,
        (viewport, green_side_view, &draws),
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        1.0,
        1,
    );

    if !gathers {
        joints_take_no_light_from_outside(&mut renderer, &mut stores, viewport, &draws, light);
    }

    // Verify `ViewMode::Image("bounce light irradiance")` renders cleanly without validation errors.
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            bounce_light: Some(light),
            view_mode: Some(ViewMode::Image("bounce light irradiance")),
            ..stores.data(viewport, viewpoint, &draws)
        },
    );
    let atlas_pixels = frame_pixels(&mut renderer);
    let atlas_nonzero = atlas_pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 0 || px[1] > 0 || px[2] > 0)
        .count();
    assert!(
        atlas_nonzero > 64,
        "bounce light irradiance debug view should show active probe texels, got {atlas_nonzero}"
    );

    // Check sealed exterior chamber behind the back wall for zero light leak.
    let leak_view = look_at(
        Vec3::new(0.275, 0.25, 0.86),
        Vec3::new(0.275, 0.25, 0.62),
        60.0,
        0.01,
    );
    let leak_light = render_bounce_frames(
        &mut renderer,
        &mut stores,
        (viewport, leak_view, &draws),
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        1.0,
        4,
    );
    assert_all_finite(&leak_light, "cornell exterior leak");
    let leak_mean = leak_light.iter().copied().sum::<Vec3>() / leak_light.len() as f32;
    let leak_lum = luminance(leak_mean);
    assert!(
        leak_lum < 0.01,
        "light leaked into sealed exterior chamber behind Cornell box: mean={leak_mean}, \
         lum={leak_lum:.4}"
    );

    // Verify peeking non-bounce shading channels (`BaseColor`, `Occlusion`) retains warm probe
    // atlases without triggering re-settling on the next bounce-lit frame.
    for channel in [Channel::BaseColor, Channel::Occlusion] {
        render_without_ui(
            &mut renderer,
            RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                bounce_light: Some(light),
                view_mode: Some(ViewMode::Shading(channel)),
                ..stores.data(viewport, viewpoint, &draws)
            },
        );
    }
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            bounce_light: Some(light),
            view_mode: Some(ViewMode::Shading(Channel::BounceLight)),
            ..stores.data(viewport, viewpoint, &draws)
        },
    );
    assert!(
        !renderer.bounce_light_settling(),
        "peeking BaseColor/Occlusion channels must retain warm probes without triggering re-settling"
    );

    let lights = gathers.then(|| follows_dimmed_lamps(&mut renderer, &mut stores, view, light));

    // Verify `ViewMode::PathTraced` with `bounce_light: Some(...)` clears `bounce_light_settling()`
    // even when probes were actively settling on the preceding frame.
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            cut: true,
            bounce_light: Some(light),
            view_mode: Some(ViewMode::Shading(Channel::BounceLight)),
            ..stores.data(viewport, viewpoint, &draws)
        },
    );
    assert!(
        renderer.bounce_light_settling(),
        "a cut frame with bounce_light must begin settling before switching to PathTraced"
    );
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            bounce_light: Some(light),
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(1),
                bounces: 1,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        },
    );
    assert!(
        !renderer.bounce_light_settling(),
        "ViewMode::PathTraced with bounce_light: Some(...) must report bounce_light_settling() == false"
    );

    if let Some(lights) = lights {
        stores.lights = lights;
    }

    // Compare bounce light energy per surface against path-traced indirect light (paths(8) - paths(0)).
    let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));
    let red_side_inside = parts_inside(
        &mut renderer,
        &mut stores,
        (viewport, red_side_view, &parts),
    );
    let (tall_red_side, tall_px) = mean_over(&red_side_img, &red_side_inside, &[18]);
    let green_side_inside = parts_inside(
        &mut renderer,
        &mut stores,
        (viewport, green_side_view, &parts),
    );
    let (short_green_side, short_px) = mean_over(&green_side_img, &green_side_inside, &[15]);
    let all = traced_light(&mut renderer, &mut stores, view, 128, 8);
    let direct = traced_light(&mut renderer, &mut stores, view, 128, 0);
    assert_eq!(all.len(), direct.len(), "matching path-traced frames");
    let indirect: Vec<Vec3> = all
        .iter()
        .zip(&direct)
        .map(|(a, d)| (*a - *d).max(Vec3::ZERO))
        .collect();

    let surfaces: [(&str, &[i32]); 7] = [
        ("floor", &[0]),
        ("ceiling", &[1, 2, 3, 4, 5, 6, 7, 8, 22]),
        ("back wall", &[9]),
        ("green wall", &[10]),
        ("red wall", &[11]),
        ("short block", &[12, 13, 14, 15, 16]),
        ("tall block", &[17, 18, 19, 20, 21]),
    ];
    let mut worst_bright_err = 0.0f32;
    let mut bounce_total = 0.0f64;
    let mut paths_total = 0.0f64;
    let mut missed = Vec::new();
    for (name, quads) in surfaces {
        let (bounce, count) = mean_over(&bounced, &inside, quads);
        let (paths, _) = mean_over(&indirect, &inside, quads);
        if count < 30 {
            continue;
        }
        let bounce_lum = luminance(bounce);
        let paths_lum = luminance(paths);
        bounce_total += f64::from(bounce_lum) * count as f64;
        paths_total += f64::from(paths_lum) * count as f64;
        let ratio = bounce_lum / paths_lum.max(1e-6);
        let err = (ratio - 1.0).abs();
        let abs_err = (bounce_lum - paths_lum).abs();
        println!(
            "cornell {name}: bounce={bounce_lum:.4}, paths={paths_lum:.4}, ratio={ratio:.3} \
             ({:+.1}%, abs={abs_err:.4}) over {count} px",
            100.0 * (ratio - 1.0)
        );
        if paths_lum >= 0.08 {
            worst_bright_err = worst_bright_err.max(err);
            if err > most_err {
                missed.push(format!("{name}: {:+.1}%", 100.0 * (ratio - 1.0)));
            }
        } else if abs_err > 0.025 || err > 0.40 {
            missed.push(format!(
                "{name}: {:+.1}% (abs={abs_err:.4})",
                100.0 * (ratio - 1.0)
            ));
        }
    }
    let scene_err = ((bounce_total / paths_total.max(1e-9)) - 1.0).abs();
    println!(
        "cornell_box_color_bleed_and_energy: settled in {settle_frames} frames, \
         worst_bright_err={:.1}%, scene_err={:.1}%, exterior_leak_lum={leak_lum:.5}",
        100.0 * worst_bright_err,
        100.0 * scene_err
    );
    // Verify red color bleed on the tall block's red-facing side (quad 18) and green color bleed on
    // the short block's green-facing side (quad 15), captured right after settling above.
    println!(
        "cornell color bleed: tall_red_side={tall_red_side} ({tall_px} px), \
         short_green_side={short_green_side} ({short_px} px)"
    );
    assert!(
        tall_px >= 16,
        "tall block red-facing side visible: {tall_px}"
    );
    assert!(
        tall_red_side.x > tall_red_side.y * 1.15 && tall_red_side.x > tall_red_side.z * 1.15,
        "expected red color bleed on white tall block facing red wall: {tall_red_side}"
    );
    assert!(
        short_px >= 16,
        "short block green-facing side visible: {short_px}"
    );
    assert!(
        short_green_side.y > short_green_side.x * 1.10
            && short_green_side.y > short_green_side.z * 1.15,
        "expected green color bleed on white short block facing green wall: {short_green_side}"
    );
    assert!(
        missed.is_empty() && scene_err <= 0.15,
        "Cornell box bounce energy strayed from paths(8)-paths(0) (scene_err={:.1}%): {}",
        100.0 * scene_err,
        missed.join("; ")
    );

    shut_down(renderer);
}

/// Verifies an emissive-only Cornell box illuminates walls and floor with zero analytic lights.
///
/// Uses `cornell_box.txt` with zero lights and zero sky so all illumination arrives through the
/// `frame.probes.irradiance != 0` unlit bypass and 16-ray MIS probe emitter NEE.
pub(crate) fn bounce_light_emissive_only_cornell_box_lights_without_direct_lights() {
    let mut scene = SimpleBox::read(include_str!("../references/cornell_box.txt"));
    scene.camera = (
        Vec3::new(0.278, 0.273, -0.25),
        Vec3::new(0.278, 0.23, 0.30),
        65.0,
    );
    let [width, height] = scene.size;
    let Some(mut renderer) = bounce_renderer(width, height) else {
        return;
    };
    let mut stores = Stores::default();
    assert!(stores.lights.is_empty() && stores.sky.is_none() && stores.atmosphere.is_none());
    let draws = scene.draws(&mut stores);
    let parts = scene.parts_drawn(&mut stores);
    let (viewport, viewpoint) = (filling(scene.size), scene.viewpoint());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);

    let light = BounceLight { spacing: 0.0625 };
    let view = (viewport, viewpoint, &draws);
    let (settle_frames, lit) = settle_bounce(
        &mut renderer,
        &mut stores,
        view,
        light,
        None,
        MAX_SETTLE_FRAMES,
    );
    assert_all_finite(&lit, "emissive cornell lit");

    let bounce_channel = render_bounce_frames(
        &mut renderer,
        &mut stores,
        view,
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        1.0,
        1,
    );
    assert_all_finite(&bounce_channel, "emissive cornell bounce channel");

    let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));
    let paths = traced_light(&mut renderer, &mut stores, view, 128, 8);
    let (floor_lit, floor_px) = mean_over(&lit, &inside, &[0]);
    let (floor_paths, _) = mean_over(&paths, &inside, &[0]);
    let (floor_bounce, _) = mean_over(&bounce_channel, &inside, &[0]);
    let (back_lit, _) = mean_over(&lit, &inside, &[9]);
    let (back_paths, _) = mean_over(&paths, &inside, &[9]);
    let (green_wall, _) = mean_over(&lit, &inside, &[10]);
    let (red_wall, _) = mean_over(&lit, &inside, &[11]);
    let (short_lit, _) = mean_over(&lit, &inside, &[12, 13, 14, 15, 16]);
    let (short_paths, _) = mean_over(&paths, &inside, &[12, 13, 14, 15, 16]);
    let (tall_lit, _) = mean_over(&lit, &inside, &[17, 18, 19, 20, 21]);
    let (tall_paths, _) = mean_over(&paths, &inside, &[17, 18, 19, 20, 21]);
    println!(
        "emissive_only_cornell: settled in {settle_frames} frames; floor={floor_lit} \
         (paths={floor_paths}, bounce_ch={floor_bounce}, {floor_px} px), back={back_lit} \
         (paths={back_paths}), green={green_wall}, red={red_wall}, short={short_lit} \
         (paths={short_paths}), tall={tall_lit} (paths={tall_paths})"
    );

    // Without analytic lights or sky, normal lit view on non-emissive surfaces must come strictly
    // from probes (not unlit raw base_color ~0.71 and not black) and track 8-bounce path tracing. The
    // panel lights the tall block's askew face at a glance, which reads 24% bright between the
    // probes' ways (docs/DEFECTS.md).
    for (name, got, want, most) in [
        ("floor", floor_lit, floor_paths, 0.20),
        ("back wall", back_lit, back_paths, 0.20),
        ("short block", short_lit, short_paths, 0.20),
        ("tall block", tall_lit, tall_paths, 0.28),
    ] {
        let got_lum = luminance(got);
        let want_lum = luminance(want);
        let rel_err = (got_lum / want_lum.max(1e-6) - 1.0).abs();
        assert!(
            got_lum > 0.02 && got_lum < 0.60 && rel_err <= most,
            "emissive-only {name} strayed from paths(8): bounce={got} (lum={got_lum:.4}) vs \
             paths={want} (lum={want_lum:.4}, err={:.1}%)",
            100.0 * rel_err
        );
    }
    let floor_match = (luminance(floor_lit) / luminance(floor_bounce).max(1e-6) - 1.0).abs();
    assert!(
        floor_match < 0.05,
        "with zero direct lights, view_mode: None ({floor_lit}) must match Channel::BounceLight \
         ({floor_bounce}), proving the unlit bypass fired"
    );
    assert!(
        red_wall.x > red_wall.y * 2.5 && red_wall.x > red_wall.z * 2.5,
        "red wall should be vividly red under emissive ceiling light: {red_wall}"
    );
    assert!(
        green_wall.y > green_wall.x * 1.5 && green_wall.y > green_wall.z * 1.5,
        "green wall should be vividly green under emissive ceiling light: {green_wall}"
    );

    // Flat walls under DDGI bounce light must interpolate smoothly without probe-grid Mach bands.
    // Measure directional second-difference RMS at 2 px stride (~1/4 probe cell at 128x128), where
    // smooth ceiling-light falloff curvature is tiny while probe-grid cliffs spike by ~2x. 4,096
    // paths a pixel measure 0.0136, 0.0153 and 0.0188 on these walls, so none is held under those.
    let mut banding_failures = Vec::new();
    for (name, quads, limit) in [
        ("back wall", &[9][..], 0.015f32),
        ("green wall", &[10][..], 0.018f32),
        ("red wall", &[11][..], 0.020f32),
    ] {
        let (rms2, samples) = wall_banding_rms(&lit, &inside, scene.size, quads, 2);
        println!("emissive_only_cornell banding {name} ({samples} samples): rms2={rms2:.4}");
        assert!(
            samples >= 100,
            "expected >= 100 interior curvature samples on {name}, got {samples}"
        );
        if rms2 > limit {
            banding_failures.push(format!("{name}: rms2={rms2:.4} > {limit:.4}"));
        }
    }

    // Emission is light: 3 stops under the given exposure, an adapted one takes the same 3 stops
    // off what the probes hold of it, off the emitter and off paths.
    let down = math::libm::log2f(8.0 / 1.2);
    let adapted = AutoExposure {
        min: down,
        max: down,
        ..AutoExposure::default()
    };
    let mut dimmed = |view_mode| {
        for frame in 1..=200 {
            let data = RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                auto_exposure: Some(adapted),
                bounce_light: Some(light),
                view_mode,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            let settled = match view_mode {
                None => frame >= 2 && !renderer.bounce_light_settling(),
                Some(_) => renderer.path_traced() == Some(32),
            };
            if settled {
                return light_read(&renderer);
            }
        }
        panic!("{view_mode:?} never settled");
    };
    let dim = dimmed(None);
    let dim_paths = dimmed(Some(ViewMode::PathTraced {
        samples: Some(32),
        bounces: 8,
    }));
    for (what, dim, full) in [("raster", &dim, &lit), ("paths", &dim_paths, &paths)] {
        for (part, quads) in [("floor", 0), ("back wall", 9), ("emitter", 22)] {
            let [dim, full] = [dim, full].map(|light| mean_over(light, &inside, &[quads]).0);
            let kept = 8.0 * luminance(dim) / luminance(full);
            assert!(
                (kept - 1.0).abs() < 0.05,
                "{what}: 3 stops down, the {part} shows {kept} times an eighth of {full}"
            );
        }
    }

    // With bounce light disabled on a lightless emissive scene, emissive panels must still show
    // their emission on top of base color instead of rendering solid black.
    renderer.read_light(true);
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            bounce_light: None,
            ..stores.data(viewport, viewpoint, &draws)
        },
    );
    let no_bounce = light_read(&renderer);
    let (emitter_unlit, emitter_px) = mean_over(&no_bounce, &inside, &[22]);
    let (back_unlit, _) = mean_over(&no_bounce, &inside, &[9]);
    println!(
        "emissive_only_cornell no_bounce: emitter={emitter_unlit} ({emitter_px} px), \
         back={back_unlit}"
    );
    assert!(
        banding_failures.is_empty(),
        "probe-grid banding on Cornell box walls: {}",
        banding_failures.join("; ")
    );
    assert!(
        emitter_px >= 10 && luminance(emitter_unlit) > 1.0,
        "emissive ceiling quad should remain bright when bounce light is off: \
         {emitter_unlit} ({emitter_px} px)"
    );
    assert!(
        luminance(back_unlit) > 0.65,
        "non-emissive walls should keep unlit base color when scene has no lights: {back_unlit}"
    );

    shut_down(renderer);

    // The light the view gathers itself takes an emitter's as the probes do.
    let tracing = if WALKED.load(Ordering::Relaxed) {
        Tracing::Walked
    } else {
        Tracing::Queried
    };
    let Some(mut renderer) = bounce_renderer_with(width, height, tracing, true) else {
        return;
    };
    let mut stores = Stores::default();
    let draws = scene.draws(&mut stores);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    renderer.read_light(true);
    let mut gathered = |auto_exposure| {
        for _ in 0..MAX_SETTLE_FRAMES {
            let data = RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                auto_exposure,
                bounce_light: Some(light),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        luminance(mean_over(&light_read(&renderer), &inside, &[0]).0)
    };
    let (full, dim) = (gathered(None), gathered(Some(adapted)));
    let paths = luminance(floor_paths);
    assert!(
        (full / paths - 1.0).abs() < 0.1 && (8.0 * dim / full - 1.0).abs() < 0.05,
        "the floor gathers {full}, {dim} 3 stops down, and paths find {paths}"
    );
    shut_down(renderer);
}

/// Verifies temporal stability (p99 <= 4 sRGB levels), spatial wall smoothness, and determinism.
pub(crate) fn bounce_light_static_scene_pixel_percentile_stability() {
    let mut scene = SimpleBox::read(include_str!("../references/cornell_box_lights.txt"));
    scene.camera = (
        Vec3::new(0.278, 0.273, 0.02),
        Vec3::new(0.278, 0.273, 0.5),
        80.0,
    );
    let [width, height] = scene.size;
    let light = BounceLight { spacing: 0.125 };

    struct StabilityRun {
        settle_frames: u32,
        sequence: Vec<Vec<Vec3>>,
        final_pixels: Vec<u8>,
        bounce_only: Vec<Vec3>,
        inside: Vec<i32>,
    }

    // Draws until light has settled, and `before` frames more. Then a frame without bounce light lets the
    // probes go, and they start over.
    let run_once = |before: u32| -> Option<StabilityRun> {
        let mut renderer = bounce_renderer(width, height)?;
        let mut stores = Stores {
            lights: scene.lights.clone(),
            ..Stores::default()
        };
        let draws = scene.draws(&mut stores);
        let parts = scene.parts_drawn(&mut stores);
        let (viewport, viewpoint) = (filling(scene.size), scene.viewpoint());
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);

        let view = (viewport, viewpoint, &draws);
        // Both runs settle via `settle_bounce`. Under `Tracing::Walked`, a busy CPU can spread the
        // meshes' hierarchies over more frames (`BUILD_TIME`), so the runs may settle in different
        // counts. Once they've started over, each frame from there on is the same in both.
        let most = MAX_SETTLE_FRAMES;
        settle_bounce(&mut renderer, &mut stores, view, light, None, most);
        for frame in 0..=before {
            let data = RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                bounce_light: (frame != before).then_some(light),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let (settle_frames, _) = settle_bounce(&mut renderer, &mut stores, view, light, None, most);

        let mut sequence = Vec::with_capacity(16);
        let mut final_pixels = Vec::new();
        renderer.read_light(true);
        for step in 0..16 {
            let data = RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                bounce_light: Some(light),
                // Use `Channel::BounceLight` so `kept_view` never short-circuits probe updates
                // and temporal jitter is measured directly on steady-state bounce light.
                view_mode: Some(ViewMode::Shading(Channel::BounceLight)),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            sequence.push(light_read(&renderer));
            if step == 15 {
                final_pixels = frame_pixels(&mut renderer);
            }
        }
        let bounce_only = render_bounce_frames(
            &mut renderer,
            &mut stores,
            view,
            light,
            Some(ViewMode::Shading(Channel::BounceLight)),
            1.0,
            1,
        );
        let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));
        shut_down(renderer);
        Some(StabilityRun {
            settle_frames,
            sequence,
            final_pixels,
            bounce_only,
            inside,
        })
    };

    let Some(StabilityRun {
        settle_frames,
        sequence: seq_a,
        final_pixels: pixels_a,
        bounce_only,
        inside,
    }) = run_once(0)
    else {
        return;
    };
    let mut worst_step_p99 = 0.0f32;
    let mut worst_step_max = 0.0f32;
    for pair in seq_a.windows(2) {
        let (_, p99, max) = srgb_delta_stats(&pair[0], &pair[1]);
        worst_step_p99 = worst_step_p99.max(p99);
        worst_step_max = worst_step_max.max(max);
    }
    let (span_mean, span_p99, span_max) = srgb_delta_stats(&seq_a[0], &seq_a[15]);
    println!(
        "static_stability: settled in {settle_frames} frames; consecutive p99={worst_step_p99:.2} \
         (max={worst_step_max:.2}); 16-frame span mean={span_mean:.2}, p99={span_p99:.2}, \
         max={span_max:.2} sRGB levels"
    );
    assert!(
        worst_step_p99 <= 4.0,
        "consecutive frame p99 sRGB delta {worst_step_p99:.2} exceeds 4.0 levels"
    );
    assert!(
        span_p99 <= 4.0,
        "16-frame span p99 sRGB delta {span_p99:.2} exceeds 4.0 levels (crawling mottling)"
    );

    // Spatial smoothness on a flat patch of the white back wall (quad 9) in Channel::BounceLight:
    // check local high-frequency roughness against each pixel's 3x3 neighborhood mean.
    let mut patch_sum = 0.0;
    let mut laplacian_sq = 0.0f32;
    let mut laplacian_count = 0usize;
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            let idx = (y * width + x) as usize;
            if inside[idx] != 9 {
                continue;
            }
            let mut neighbor_sum = 0.0f32;
            let mut all_wall = true;
            for dy in -1..=1i32 {
                for dx in -1..=1i32 {
                    let ni = ((y as i32 + dy) as u32 * width + (x as i32 + dx) as u32) as usize;
                    if inside[ni] != 9 {
                        all_wall = false;
                        break;
                    }
                    neighbor_sum += luminance(bounce_only[ni]);
                }
            }
            if !all_wall {
                continue;
            }
            let lum = luminance(bounce_only[idx]);
            patch_sum += lum;
            let local_mean = neighbor_sum / 9.0;
            let diff = lum - local_mean;
            laplacian_sq += diff * diff;
            laplacian_count += 1;
        }
    }
    assert!(
        laplacian_count >= 100,
        "expected >= 100 interior back-wall pixels, got {laplacian_count}"
    );
    let patch_mean = patch_sum / laplacian_count as f32;
    assert!(
        patch_mean.is_finite() && patch_mean > 0.0,
        "expected bounce light on the back wall, got {patch_mean}"
    );
    let local_rms = (laplacian_sq / laplacian_count as f32).sqrt();
    let rel_roughness = local_rms / patch_mean;
    println!(
        "static_stability wall patch ({laplacian_count} px): mean={patch_mean:.4}, \
         local_rms={local_rms:.5}, rel_roughness={rel_roughness:.4}"
    );
    assert!(
        rel_roughness < 0.025,
        "back wall bounce light shows excessive spatial mottling: rel_roughness={rel_roughness:.4}"
    );

    // Determinism: once its probes start over, a fresh second renderer must produce byte-identical
    // pixels, whatever it drew before.
    let StabilityRun {
        settle_frames: settle_frames_b,
        sequence: seq_b,
        final_pixels: pixels_b,
        ..
    } = run_once(20).expect("second renderer matches first");
    assert_eq!(
        pixels_a, pixels_b,
        "two fresh renderers running identical bounce-light frames diverged in sRGB pixels, \
         settled in {settle_frames} and {settle_frames_b} frames"
    );
    assert_eq!(
        seq_a[15], seq_b[15],
        "two fresh renderers running identical bounce-light frames diverged in HDR light"
    );
}

/// Verifies half-float moments of how near rays end stay finite at extreme spacings (128 and 0.03125).
pub(crate) fn bounce_light_extreme_spacing_fp16_no_nan_or_inf() {
    const SIZE: u32 = 96;
    let viewport = filling([SIZE, SIZE]);
    let frames = unless_lavapipe(30, 10);

    // Case 1: Large spacing = 128.0 at macro scale so cascade 0 = 128, cascade 1 = 256,
    // cascade 2 = 512 (old world-space moments overflowed FP16 65,504 to +Inf/NaN).
    {
        let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
            return;
        };
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, y| {
            if y < 2 {
                [0.6, 0.7, 0.9]
            } else {
                [0.1, 0.1, 0.1]
            }
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            color: Vec3::splat(3.0),
            ..sun(Vec3::new(0.4, -0.8, -0.4), None)
        }];
        let mut draws = Draws::default();
        let floor_mat = Material {
            base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        };
        let wall_mat = Material {
            base_color: Vec4::new(0.8, 0.2, 0.15, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        };
        push_box(
            &mut stores,
            &mut draws,
            None,
            "macro floor",
            [
                Vec3::new(-12000.0, -50.0, -12000.0),
                Vec3::new(12000.0, 0.0, 12000.0),
            ],
            &floor_mat,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "macro red wall",
            [
                Vec3::new(-6000.0, 0.0, -4000.0),
                Vec3::new(6000.0, 3500.0, -3400.0),
            ],
            &wall_mat,
        );
        let viewpoint = look_at(
            Vec3::new(0.0, 1200.0, 7500.0),
            Vec3::new(0.0, 600.0, -3400.0),
            60.0,
            2.0,
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let light = BounceLight { spacing: 128.0 };
        let bounce = render_bounce_frames(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            light,
            Some(ViewMode::Shading(Channel::BounceLight)),
            1.0,
            frames,
        );
        assert_all_finite(&bounce, "spacing=128 bounce");
        let max_lum = bounce.iter().copied().map(luminance).fold(0.0f32, f32::max);
        let mean_lum = bounce.iter().copied().map(luminance).sum::<f32>() / bounce.len() as f32;
        println!(
            "extreme_spacing(128.0): {frames} frames, mean_lum={mean_lum:.4}, max_lum={max_lum:.4}"
        );
        assert!(
            mean_lum > 1e-4 && max_lum < 100.0,
            "spacing=128.0 bounce light out of bounds: mean={mean_lum}, max={max_lum}"
        );
        shut_down(renderer);
    }

    // Case 2: Tiny spacing = 0.03125 in a miniature room (old FP16 subnormal underflow).
    {
        let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
            return;
        };
        let mut stores = Stores {
            lights: vec![RenderLight {
                kind: RenderLightKind::Point,
                position: Vec3::new(0.0, 0.16, 0.0),
                direction: Vec3::NEG_Y,
                color: Vec3::splat(0.08),
                range: None,
                shadow_distance: None,
                size: 0.0,
            }],
            ..Stores::default()
        };
        let mut draws = Draws::default();
        let white = Material {
            base_color: Vec4::new(0.75, 0.75, 0.75, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        };
        let red = Material {
            base_color: Vec4::new(0.85, 0.1, 0.1, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        };
        push_box(
            &mut stores,
            &mut draws,
            None,
            "mini floor",
            [Vec3::new(-0.25, -0.05, -0.25), Vec3::new(0.25, 0.0, 0.25)],
            &white,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "mini ceiling",
            [Vec3::new(-0.25, 0.25, -0.25), Vec3::new(0.25, 0.30, 0.25)],
            &white,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "mini back wall",
            [Vec3::new(-0.25, 0.0, -0.30), Vec3::new(0.25, 0.25, -0.25)],
            &white,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "mini red wall",
            [Vec3::new(-0.30, 0.0, -0.25), Vec3::new(-0.25, 0.25, 0.25)],
            &red,
        );
        let viewpoint = look_at(
            Vec3::new(0.05, 0.12, 0.22),
            Vec3::new(0.0, 0.10, -0.25),
            65.0,
            0.005,
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let light = BounceLight { spacing: 0.03125 };
        let bounce = render_bounce_frames(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            light,
            Some(ViewMode::Shading(Channel::BounceLight)),
            1.0,
            frames,
        );
        assert_all_finite(&bounce, "spacing=0.03125 bounce");
        let max_lum = bounce.iter().copied().map(luminance).fold(0.0f32, f32::max);
        let mean_lum = bounce.iter().copied().map(luminance).sum::<f32>() / bounce.len() as f32;
        println!(
            "extreme_spacing(0.03125): {frames} frames, mean_lum={mean_lum:.4}, max_lum={max_lum:.4}"
        );
        assert!(
            mean_lum > 1e-4 && max_lum < 100.0,
            "spacing=0.03125 bounce light out of bounds: mean={mean_lum}, max={max_lum}"
        );
        shut_down(renderer);
    }
}

/// Verifies diffuse-only probe hits and radiance clamping resist specular and emissive fireflies.
pub(crate) fn bounce_light_bright_specular_and_emissive_firefly_resistance() {
    const SIZE: u32 = 96;
    let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores {
        lights: vec![RenderLight {
            color: Vec3::splat(1.0e6),
            ..sun(Vec3::new(0.25, -0.95, -0.18), None)
        }],
        ..Stores::default()
    };
    let mut draws = Draws::default();
    let mut parts = Draws::default();
    let mirror = Material {
        base_color: Vec4::new(0.95, 0.95, 0.95, 1.0),
        workflow: metallic(1.0, 0.045),
        ..Material::default()
    };
    let dark_glossy = Material {
        base_color: Vec4::new(0.01, 0.01, 0.01, 1.0),
        workflow: metallic(0.0, 0.045),
        ..Material::default()
    };
    let matte_receiver = Material {
        base_color: Vec4::new(0.75, 0.75, 0.75, 1.0),
        workflow: metallic(0.0, 0.95),
        ..Material::default()
    };
    let hot_strip = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 1.0),
        emissive: Vec3::splat(1.0e5),
        ..Material::default()
    };

    // Smooth metallic mirror floor (`roughness = 0.045`) directly under the 1e6 lux sun.
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 0)),
        "mirror floor",
        [Vec3::new(-4.0, -0.2, -4.0), Vec3::new(4.0, 0.0, 4.0)],
        &mirror,
    );
    // Smooth dark dielectric panel (`roughness = 0.045`) also hit by the 1e6 lux sun.
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 1)),
        "glossy panel",
        [Vec3::new(-1.5, 0.0, -0.8), Vec3::new(1.5, 0.1, 0.8)],
        &dark_glossy,
    );
    // Matte white receiver wall facing the mirror and narrow 1e5 emissive strip.
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 2)),
        "receiver wall",
        [Vec3::new(-3.0, 0.0, -2.8), Vec3::new(3.0, 2.5, -2.5)],
        &matte_receiver,
    );
    // Thin 1e5 bright emissive strip on the right side facing the receiver wall.
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 3)),
        "emissive strip",
        [Vec3::new(2.6, 0.8, -1.2), Vec3::new(2.7, 1.0, -1.1)],
        &hot_strip,
    );

    let viewport = filling([SIZE, SIZE]);
    let viewpoint = look_at(
        Vec3::new(-0.5, 1.3, 2.6),
        Vec3::new(0.0, 1.1, -2.5),
        60.0,
        0.05,
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);

    let light = BounceLight { spacing: 0.5 };
    let bounce = render_bounce_frames(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        1.0,
        30,
    );
    assert_all_finite(&bounce, "firefly resistance bounce");

    let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));
    let (wall_mean, wall_px) = mean_over(&bounce, &inside, &[2]);
    let wall_max = bounce
        .iter()
        .zip(&inside)
        .filter(|(_, p)| **p == 2)
        .map(|(c, _)| luminance(*c))
        .fold(0.0f32, f32::max);
    let wall_lum = luminance(wall_mean);
    let full_max = bounce.iter().copied().map(luminance).fold(0.0f32, f32::max);
    println!(
        "firefly_resistance: 30 frames, wall_mean_lum={wall_lum:.2}, wall_max_lum={wall_max:.2} \
         ({wall_px} px), full_max_lum={full_max:.2}"
    );
    assert!(wall_px >= 100, "receiver wall visible: {wall_px} px");
    // Bounded indirect luminance: well below FP16 saturation (65,504), no GGX specular explosion.
    assert!(
        wall_lum > 0.1 && wall_max < 20_000.0 && full_max <= 65_504.0,
        "indirect luminance out of expected firefly-safe range: wall_mean={wall_lum}, \
         wall_max={wall_max}, full_max={full_max}"
    );
    // Check wall does not have extreme isolated firefly spikes relative to its mean.
    assert!(
        wall_max < wall_lum * 8.0 + 10.0,
        "firefly spike detected on receiver wall: max={wall_max} vs mean={wall_lum}"
    );

    shut_down(renderer);
}

/// Bounce light's probes see a lamp past its own bulb, as far as its size reaches.
///
/// A lamp hangs in a closed room, in the open and then in a white cube its sphere holds. The floor
/// gets as much bounce light either way. A lamp of no size in the cube lights none. In a white shade,
/// open above and below, where no probe stands, the room gets as much of the light that paths find
/// as in the open.
pub(crate) fn bounce_light_of_a_lamp_passes_its_own_bulb() {
    const SIZE: [u32; 2] = [96, 72];
    let viewport = filling(SIZE);
    let viewpoint = look_at(
        Vec3::new(1.3, 1.0, 1.3),
        Vec3::new(-0.4, 0.2, -0.4),
        60.0,
        0.05,
    );
    // Each in a renderer of its own, as probes keep light from frame to frame.
    let run = |size: f32, bulb: bool, shade: bool| -> Option<(f32, f32)> {
        let mut renderer = bounce_renderer(SIZE[0], SIZE[1])?;
        let lamp = Vec3::new(0.0, 1.3, 0.0);
        let mut stores = Stores {
            lights: vec![RenderLight {
                kind: RenderLightKind::Point,
                position: lamp,
                direction: Vec3::NEG_Y,
                color: Vec3::splat(6.0),
                range: None,
                shadow_distance: None,
                size,
            }],
            ..Stores::default()
        };
        let white = Material {
            base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        };
        let mut draws = Draws::default();
        // The room's floor, ceiling and walls, 0.2 thick round 3 by 2 by 3.
        for (name, corners) in [
            ("floor", [[-1.7, -0.2, -1.7], [1.7, 0.0, 1.7]]),
            ("ceiling", [[-1.7, 2.0, -1.7], [1.7, 2.2, 1.7]]),
            ("left wall", [[-1.7, 0.0, -1.7], [-1.5, 2.0, 1.7]]),
            ("right wall", [[1.5, 0.0, -1.7], [1.7, 2.0, 1.7]]),
            ("back wall", [[-1.5, 0.0, -1.7], [1.5, 2.0, -1.5]]),
            ("front wall", [[-1.5, 0.0, 1.5], [1.5, 2.0, 1.7]]),
        ] {
            let corners = corners.map(Vec3::from_array);
            push_box(&mut stores, &mut draws, None, name, corners, &white);
        }
        if bulb {
            let corners = [lamp - 0.04, lamp + 0.04];
            push_box(&mut stores, &mut draws, None, "bulb", corners, &white);
        }
        if shade {
            let lining = Material {
                base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
                ..white
            };
            for (name, min, max) in [
                ("shade's left", [-0.17, -0.25, -0.17], [-0.15, 0.25, 0.17]),
                ("shade's right", [0.15, -0.25, -0.17], [0.17, 0.25, 0.17]),
                ("shade's back", [-0.15, -0.25, -0.17], [0.15, 0.25, -0.15]),
                ("shade's front", [-0.15, -0.25, 0.15], [0.15, 0.25, 0.17]),
            ] {
                let corners = [min, max].map(|corner| lamp + Vec3::from_array(corner));
                push_box(&mut stores, &mut draws, None, name, corners, &lining);
            }
        }
        let view = (viewport, viewpoint, &draws);
        let light = render_bounce_frames(
            &mut renderer,
            &mut stores,
            view,
            BounceLight { spacing: 0.5 },
            Some(ViewMode::Shading(Channel::BounceLight)),
            1.0,
            40,
        );
        assert_all_finite(&light, "a lamp's bounce light");
        let shown = mean_luminance(&light);
        // Beside the paths', where they aren't shut in.
        let mut of_paths = 0.0;
        if !bulb {
            let [all, straight] = [32, 0].map(|bounces| {
                mean_luminance(&traced_light(
                    &mut renderer,
                    &mut stores,
                    view,
                    256,
                    bounces,
                ))
            });
            of_paths = shown / (all - straight);
        }
        shut_down(renderer);
        Some((shown, of_paths))
    };
    let Some((in_the_open, open_of_paths)) = run(0.08, false, false) else {
        return;
    };
    let (in_its_bulb, _) = run(0.08, true, false).expect("a renderer");
    let (shut_in, _) = run(0.0, true, false).expect("a renderer");
    let (_, shaded_of_paths) = run(0.08, false, true).expect("a renderer");
    println!(
        "of the paths' light: {open_of_paths:.3} in the open, {shaded_of_paths:.3} in a shade"
    );
    assert!(
        (shaded_of_paths / open_of_paths - 1.0).abs() < 0.05,
        "a lamp gives {shaded_of_paths:.3} of the paths' bounced light in a shade, and \
         {open_of_paths:.3} in the open"
    );
    println!("in the open {in_the_open}, in its bulb {in_its_bulb}, shut in {shut_in}");
    assert!(in_the_open > 0.1, "the lamp lights the room: {in_the_open}");
    let off = (in_its_bulb / in_the_open - 1.0).abs();
    assert!(
        off < 0.1,
        "in its bulb {in_its_bulb}, in the open {in_the_open}"
    );
    assert!(shut_in < in_the_open * 0.1, "shut in, it lights {shut_in}");
}

/// Verifies single-sided solid glass transmits bounce light cleanly without blacking out probes.
pub(crate) fn bounce_light_solid_glass_transmits_without_blackout() {
    const SIZE: [u32; 2] = [128, 96];
    let viewport = filling(SIZE);
    let viewpoint = look_at(
        Vec3::new(-1.35, 1.35, 1.35),
        Vec3::new(-0.45, 0.25, 0.0),
        60.0,
        0.05,
    );

    let run_divider = |use_glass: bool| -> Option<(u32, Vec3, Vec3, f32, usize)> {
        let mut renderer = bounce_renderer(SIZE[0], SIZE[1])?;
        let mut stores = Stores {
            lights: vec![RenderLight {
                kind: RenderLightKind::Point,
                position: Vec3::new(0.85, 1.1, 0.0),
                direction: Vec3::NEG_Y,
                color: Vec3::splat(16.0),
                range: None,
                shadow_distance: None,
                size: 0.0,
            }],
            ..Stores::default()
        };
        let mut draws = Draws::default();
        let mut parts = Draws::default();
        let white = Material {
            base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
            workflow: metallic(0.0, 0.95),
            specular: 0.0,
            double_sided: false,
            ..Material::default()
        };
        let red = Material {
            base_color: Vec4::new(0.9, 0.05, 0.04, 1.0),
            workflow: metallic(0.0, 0.95),
            specular: 0.0,
            double_sided: false,
            ..Material::default()
        };
        let divider = if use_glass {
            Material {
                base_color: Vec4::ONE,
                workflow: metallic(0.0, 0.0),
                transmission: 1.0,
                ior: 1.5,
                volume: Some(Volume {
                    attenuation_color: Vec3::ONE,
                    attenuation_distance: f32::INFINITY,
                }),
                double_sided: false,
                ..Material::default()
            }
        } else {
            Material {
                base_color: Vec4::new(0.02, 0.02, 0.02, 1.0),
                workflow: metallic(0.0, 1.0),
                specular: 0.0,
                double_sided: false,
                ..Material::default()
            }
        };

        // White floor on the receiving side (left of divider).
        push_box(
            &mut stores,
            &mut draws,
            Some((&mut parts, 0)),
            "white floor",
            [Vec3::new(-2.0, -0.2, -2.0), Vec3::new(1.5, 0.0, 2.0)],
            &white,
        );
        // Brightly lit red wall on the right side (+X).
        push_box(
            &mut stores,
            &mut draws,
            Some((&mut parts, 1)),
            "red wall",
            [Vec3::new(1.2, 0.0, -2.0), Vec3::new(1.5, 2.2, 2.0)],
            &red,
        );
        // Ceiling & side enclosure so light travels through the divider rather than around it.
        push_box(
            &mut stores,
            &mut draws,
            None,
            "ceiling",
            [Vec3::new(-2.0, 2.2, -2.0), Vec3::new(1.5, 2.5, 2.0)],
            &white,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "back wall",
            [Vec3::new(-2.0, 0.0, -2.2), Vec3::new(1.5, 2.2, -2.0)],
            &white,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "front wall",
            [Vec3::new(-2.0, 0.0, 2.0), Vec3::new(1.5, 2.2, 2.2)],
            &white,
        );
        // Single-sided solid glass block (or opaque control wall) between lit red wall and floor.
        push_box(
            &mut stores,
            &mut draws,
            Some((&mut parts, 5)),
            "divider",
            [Vec3::new(-0.15, 0.0, -2.0), Vec3::new(0.15, 2.2, 2.0)],
            &divider,
        );

        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);

        let light = BounceLight { spacing: 0.4 };
        let (frames, bounce) = settle_bounce(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            light,
            Some(ViewMode::Shading(Channel::BounceLight)),
            MAX_SETTLE_FRAMES,
        );
        assert_all_finite(&bounce, "solid glass bounce");
        let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));
        let (floor_mean, floor_px) = mean_over(&bounce, &inside, &[0]);
        // Floor pixels closest to the glass block (right half of visible floor pixels) check that
        // adjacent probes stay active instead of blacking out.
        let mut near_sum = Vec3::ZERO;
        let mut near_px = 0usize;
        let mut min_floor_lum = f32::INFINITY;
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let i = (y * SIZE[0] + x) as usize;
                if inside[i] == 0 {
                    let lum = luminance(bounce[i]);
                    min_floor_lum = min_floor_lum.min(lum);
                    if x >= SIZE[0] / 2 {
                        near_sum += bounce[i];
                        near_px += 1;
                    }
                }
            }
        }
        let near_mean = near_sum / near_px.max(1) as f32;
        shut_down(renderer);
        Some((frames, floor_mean, near_mean, min_floor_lum, floor_px))
    };

    let Some((glass_frames, glass_floor, glass_near, glass_min_lum, floor_px)) = run_divider(true)
    else {
        return;
    };
    let (opaque_frames, opaque_floor, _, _, _) =
        run_divider(false).expect("opaque control matches glass renderer");

    let glass_lum = luminance(glass_floor);
    let opaque_lum = luminance(opaque_floor);
    println!(
        "solid_glass: glass settled in {glass_frames}f (floor={glass_floor}, near={glass_near}, \
         min_lum={glass_min_lum:.4}, {floor_px} px); opaque settled in {opaque_frames}f \
         (floor={opaque_floor})"
    );
    assert!(floor_px >= 200, "receiving white floor visible: {floor_px}");
    assert!(
        glass_lum > 0.05 && glass_lum > opaque_lum * 3.0,
        "solid glass failed to transmit bounce light: glass={glass_floor} vs opaque={opaque_floor}"
    );
    assert!(
        glass_floor.x > glass_floor.y * 1.4 && glass_floor.x > glass_floor.z * 1.4,
        "transmitted bounce light through clear glass should carry red tint: {glass_floor}"
    );
    assert!(
        luminance(glass_near) > glass_lum * 0.5 && glass_min_lum > glass_lum * 0.25,
        "probes adjacent to solid glass blacked out: near={glass_near}, min_lum={glass_min_lum:.4}, \
         mean_lum={glass_lum:.4}"
    );
}

/// Verifies retained-scene bounce light stays accurate across a 1,024-unit floating-origin rebase.
pub(crate) fn bounce_light_follows_floating_origin_rebase() {
    const SIZE: u32 = 96;
    let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores {
        lights: vec![RenderLight {
            color: Vec3::splat(4.0),
            ..sun(Vec3::new(0.4, -0.7, -0.6), None)
        }],
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        base_color: Vec4::new(0.75, 0.75, 0.75, 1.0),
        workflow: metallic(0.0, 0.9),
        specular: 0.0,
        ..Material::default()
    });
    let red = stores.materials.add(&Material {
        base_color: Vec4::new(0.85, 0.08, 0.06, 1.0),
        workflow: metallic(0.0, 0.9),
        specular: 0.0,
        ..Material::default()
    });
    let green = stores.materials.add(&Material {
        base_color: Vec4::new(0.1, 0.75, 0.12, 1.0),
        workflow: metallic(0.0, 0.9),
        specular: 0.0,
        ..Material::default()
    });
    let (mats, shaders) = (&stores.materials, &mut stores.shaders);
    let white_draw = MeshDraw::with_material(square, white, mats, shaders);
    let red_draw = MeshDraw::with_material(square, red, mats, shaders);
    let green_draw = MeshDraw::with_material(square, green, mats, shaders);

    // Retained Scene room (never re-submitted after rebase).
    stores
        .scene
        .set(0, facing_up(4.0, Vec3::new(0.0, 0.0, 0.0)), &white_draw, 1);
    stores.scene.set(
        1,
        Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 4.0, 1.0),
            Quat::from_rotation_x(FRAC_PI_2),
            Vec3::new(0.0, 2.5, 0.0),
        ),
        &white_draw,
        2,
    );
    stores.scene.set(
        2,
        Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 2.5, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 1.25, -2.0),
        ),
        &white_draw,
        3,
    );
    stores.scene.set(
        3,
        Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 2.5, 1.0),
            Quat::from_rotation_y(FRAC_PI_2),
            Vec3::new(-2.0, 1.25, 0.0),
        ),
        &red_draw,
        4,
    );
    stores.scene.set(
        4,
        Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 2.5, 1.0),
            Quat::from_rotation_y(-FRAC_PI_2),
            Vec3::new(2.0, 1.25, 0.0),
        ),
        &green_draw,
        5,
    );

    let mut draws = Draws::default();
    draws.draw_scene();

    let viewport = filling([SIZE, SIZE]);
    let viewpoint = look_at(
        Vec3::new(0.0, 1.2, 2.6),
        Vec3::new(0.0, 1.1, -2.0),
        60.0,
        0.05,
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

    let light = BounceLight { spacing: 0.5 };
    let view = (viewport, viewpoint, &draws);
    let (settle_frames, before) = settle_bounce(
        &mut renderer,
        &mut stores,
        view,
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        MAX_SETTLE_FRAMES,
    );
    assert_all_finite(&before, "rebase before");
    let before_mean = before.iter().copied().sum::<Vec3>() / before.len() as f32;

    // Shift floating origin by (1024, 0, 0) without re-submitting retained Scene slots.
    let rebased_origin = DVec3::new(1024.0, 0.0, 0.0);
    renderer.read_light(true);
    let mut after_immediate = Vec::new();
    let mut after_traced = Vec::new();
    for step in 1..=16 {
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            origin: rebased_origin,
            bounce_light: Some(light),
            view_mode: Some(ViewMode::Shading(Channel::BounceLight)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if step == 1 {
            after_immediate = light_read(&renderer);
        }
        if step == 16 {
            after_traced = light_read(&renderer);
        }
    }
    assert_all_finite(&after_immediate, "rebase immediate");
    assert_all_finite(&after_traced, "rebase +16 frames");

    let (imm_mean_d, imm_p99, imm_max) = srgb_delta_stats(&before, &after_immediate);
    let (tr_mean_d, tr_p99, tr_max) = srgb_delta_stats(&before, &after_traced);
    let after_mean = after_traced.iter().copied().sum::<Vec3>() / after_traced.len() as f32;
    let energy_off = (luminance(after_mean) / luminance(before_mean) - 1.0).abs();
    println!(
        "floating_origin_rebase: settled in {settle_frames}f; +1f delta mean={imm_mean_d:.2} \
         p99={imm_p99:.2} max={imm_max:.2}; +16f delta mean={tr_mean_d:.2} p99={tr_p99:.2} \
         max={tr_max:.2}; energy_off={:.2}%",
        100.0 * energy_off
    );
    assert!(
        imm_p99 <= 4.0,
        "immediate post-rebase frame drifted: p99={imm_p99:.2} sRGB levels"
    );
    assert!(
        tr_p99 <= 6.0 && energy_off < 0.05,
        "post-rebase probe tracing diverged after 16 frames: p99={tr_p99:.2}, \
         energy_off={:.2}% (before={before_mean}, after={after_mean})",
        100.0 * energy_off
    );

    // Tracing paths forgets the probes, so this comes last.
    let bounced = traced_light(&mut renderer, &mut stores, view, 256, 32)
        .into_iter()
        .zip(traced_light(&mut renderer, &mut stores, view, 256, 0))
        .map(|(all, straight)| all - straight)
        .sum::<Vec3>()
        / before.len() as f32;
    let off = luminance(before_mean) / luminance(bounced) - 1.0;
    assert!(
        off.abs() < 0.1,
        "the room's bounced light is {:.1}% off paths': {before_mean} against {bounced}",
        100.0 * off
    );

    shut_down(renderer);
}

/// A cut that swaps a room for another starts bounced light over, and one that brings a room back shows
/// the light it left with from the first frame, though the other's view looked 40 times as far. What
/// blends doesn't start it over by its order, which goes with the view. Light that a wall stops which comes
/// with a cut is soon gone. What streams takes the memory of the room that isn't there where no other is
/// left.
pub(crate) fn bounce_light_of_a_room_comes_back_with_it() {
    const SIZE: u32 = 96;
    let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let mut paint = |color: [f32; 3], alpha: AlphaMode| {
        let paint = stores.materials.add(&Material {
            base_color: Vec3::from_array(color).extend(if alpha == AlphaMode::Blend {
                0.3
            } else {
                1.0
            }),
            workflow: metallic(0.0, 0.9),
            specular: 0.0,
            alpha,
            double_sided: true,
            ..Material::default()
        });
        MeshDraw::with_material(square, paint, &stores.materials, &mut stores.shaders)
    };
    let white = paint([0.75, 0.75, 0.75], AlphaMode::Opaque);
    let green = paint([0.1, 0.75, 0.12], AlphaMode::Opaque);
    let red = paint([0.85, 0.08, 0.06], AlphaMode::Opaque);
    let pane = paint([0.75, 0.75, 0.75], AlphaMode::Blend);
    // A floor, a ceiling, a wall ahead and one each side.
    let wall = |turn: Quat, at: Vec3| {
        Mat4::from_scale_rotation_translation(Vec3::new(4.0, 2.5, 1.0), turn, at)
    };
    let places = [
        facing_up(4.0, Vec3::ZERO),
        Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 4.0, 1.0),
            Quat::from_rotation_x(FRAC_PI_2),
            Vec3::new(0.0, 2.5, 0.0),
        ),
        wall(Quat::IDENTITY, Vec3::new(0.0, 1.25, -2.0)),
        wall(Quat::from_rotation_y(FRAC_PI_2), Vec3::new(-2.0, 1.25, 0.0)),
        wall(Quat::from_rotation_y(-FRAC_PI_2), Vec3::new(2.0, 1.25, 0.0)),
    ];
    let (light, channel) = (
        BounceLight { spacing: 0.5 },
        ViewMode::Shading(Channel::BounceLight),
    );
    let viewport = filling([SIZE, SIZE]);
    // The one is green round a lamp, and the other red and 40 times as large. Each comes as other entities.
    let rooms = [
        (1.0, green, Vec3::new(0.8, 1.6, 0.4)),
        (40.0, red, Vec3::new(-20.0, 60.0, 16.0)),
    ];
    let seen = |room: usize| {
        let scale = rooms[room].0;
        look_at(
            scale * Vec3::new(0.0, 1.2, 2.6),
            scale * Vec3::new(0.0, 1.1, -2.0),
            60.0,
            0.05,
        )
    };
    let bounced =
        |renderer: &mut Renderer, stores: &mut Stores, view: Viewpoint, draws: &Draws, cut| {
            let data = RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                bounce_light: Some(light),
                view_mode: Some(channel),
                cut,
                ..stores.data(viewport, view, draws)
            };
            render_without_ui(renderer, data);
            light_read(renderer)
        };
    renderer.read_light(true);
    let mut settled: [Vec<Vec3>; 2] = Default::default();
    for (visit, room) in [0, 1, 0, 1, 0].into_iter().enumerate() {
        let (scale, sides, lamp) = &rooms[room];
        for (slot, place) in (0..).zip(places) {
            let draw = if slot < 3 { &white } else { sides };
            let id = 10 * visit as u64 + u64::from(slot) + 1;
            let place = Mat4::from_scale(Vec3::splat(*scale)) * place;
            stores.scene.set(slot, place, draw, id);
        }
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Point,
            position: *lamp,
            color: Vec3::splat(scale * scale),
            range: Some(12.0 * scale),
            ..sun(Vec3::NEG_Y, None)
        }];
        let mut draws = Draws::default();
        draws.draw_scene();
        let mut panes = [-1.5, -1.0];
        if visit > 1 {
            panes.reverse();
        }
        for z in panes {
            let at = Vec3::new(1.4, 0.5, z);
            draws.push_draw(Mat4::from_translation(at), &pane, 90);
        }
        let viewpoint = seen(room);
        if visit == 0 {
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        }
        let first = bounced(&mut renderer, &mut stores, viewpoint, &draws, true);
        let mean = |light: &[Vec3]| light.iter().copied().sum::<Vec3>() / light.len() as f32;
        if visit < 2 {
            let view = (viewport, viewpoint, &draws);
            let most = MAX_SETTLE_FRAMES;
            let (_, light) =
                settle_bounce(&mut renderer, &mut stores, view, light, Some(channel), most);
            let [first, tint] = [&first, &light].map(|light| mean(light));
            println!("rooms: {room} starts at {first} and settles at {tint}");
            assert!(luminance(tint) > 0.01, "room {room} is lit: {tint}");
            assert!(
                room == 0 || first.y <= first.x,
                "the red room starts in the green one's light: {first}"
            );
            settled[room] = light;
            continue;
        }
        let before = &settled[room];
        let apart = (first.iter().zip(before)).map(|(a, b)| (luminance(*a) - luminance(*b)).abs());
        let off = apart.sum::<f32>() / before.iter().copied().map(luminance).sum::<f32>();
        println!("rooms: {room} comes back {:.1}% off", 100.0 * off);
        assert!(
            off < 0.1,
            "room {room} comes back {:.0}% off the light it left with",
            100.0 * off
        );
        // Long enough for its probes to be put by once more.
        for _ in 0..8 {
            bounced(&mut renderer, &mut stores, viewpoint, &draws, false);
        }
        if visit < 4 {
            continue;
        }
        // A wall between the lamp and the room's left half.
        let turned = Quat::from_rotation_y(FRAC_PI_2);
        stores
            .scene
            .set(5, wall(turned, Vec3::new(0.0, 1.25, 0.0)), &white, 60);
        let mut dark = bounced(&mut renderer, &mut stores, viewpoint, &draws, true);
        for _ in 0..24 {
            dark = bounced(&mut renderer, &mut stores, viewpoint, &draws, false);
        }
        let left = |light: &[Vec3]| {
            let (rows, _) = light.as_chunks::<{ SIZE as usize }>();
            let lit = rows.iter().map(|row| mean(&row[..SIZE as usize * 2 / 5]));
            luminance(lit.sum::<Vec3>())
        };
        let through = left(&dark) / left(before);
        println!(
            "rooms: {:.1}% of the light passes a new wall",
            100.0 * through
        );
        assert!(
            through < 0.1,
            "{:.0}% of the light still passes a wall that came with the cut",
            100.0 * through
        );
        // The other room's probes hold 61 MB.
        renderer.limit_memory(8 << 20);
        (stores.textures)
            .add(
                "16 MiB",
                [2048, 2048],
                vec![0x80_u8; 16 << 20],
                Texels::Data,
            )
            .expect("a texture");
        let mut waited = 0;
        while waited == 0 || !renderer.streaming().is_empty() {
            bounced(&mut renderer, &mut stores, viewpoint, &draws, false);
            waited += 1;
            assert!(waited < 60, "the texture finds no room");
        }
        renderer.limit_memory(u64::MAX);
    }
    shut_down(renderer);
}

/// Walls 0.2 thick round a room of 5 by 2.6 by 4 units, with a window in the wall at -X, 1.4 wide and
/// 1.2 high.
const ROOM: [([f32; 3], [f32; 3]); 8] = [
    ([-2.7, 2.6, -2.2], [2.7, 2.8, 2.2]),
    ([-2.7, 0.0, -2.2], [2.7, 2.6, -2.0]),
    ([-2.7, 0.0, 2.0], [2.7, 2.6, 2.2]),
    ([2.5, 0.0, -2.0], [2.7, 2.6, 2.0]),
    ([-2.7, 0.0, -2.0], [-2.5, 0.9, 2.0]),
    ([-2.7, 2.1, -2.0], [-2.5, 2.6, 2.0]),
    ([-2.7, 0.9, -2.0], [-2.5, 2.1, -0.7]),
    ([-2.7, 0.9, 0.7], [-2.5, 2.1, 2.0]),
];

/// Draws the walls of [`ROOM`], or its floor.
fn draw_room(stores: &mut Stores, draws: &mut Draws, name: &str, material: &Material) {
    let floor = [([-2.7, -0.2, -2.2], [2.7, 0.0, 2.2])];
    let boxes = if name == "floor" { &floor[..] } else { &ROOM };
    for (place, &(min, max)) in boxes.iter().enumerate() {
        let bounds = [Vec3::from_array(min), Vec3::from_array(max)];
        let name = format!("{name} {place}");
        push_box(stores, draws, None, &name, bounds, material);
    }
}

/// The mean luminance of `light`.
fn mean_luminance(light: &[Vec3]) -> f32 {
    luminance(light.iter().copied().sum::<Vec3>() / light.len() as f32)
}

/// How unevenly `light` lies beside `paths` along the foot of [`ROOM`]'s wall at -Z, as `viewpoint`
/// shows them in a square of `size` pixels: the spread of their ratio from one half cell of the finest
/// probes to the next, over its mean.
fn uneven_along_the_foot(viewpoint: Viewpoint, size: u32, light: &[Vec3], paths: &[Vec3]) -> f32 {
    let Projection::Perspective { fov, .. } = viewpoint.projection else {
        panic!("the room's view is a perspective");
    };
    let eye = viewpoint.position.as_vec3();
    let mut sums = [[0.0; 2]; 16];
    for (at, (light, paths)) in light.iter().zip(paths).enumerate() {
        let pixel = Vec2::new((at as u32 % size) as f32, (at as u32 / size) as f32) + 0.5;
        let from_middle = (pixel / size as f32 * 2.0 - 1.0) * math::libm::tanf(fov / 2.0);
        let way = viewpoint.rotation * Vec3::new(from_middle.x, -from_middle.y, -1.0);
        let point = eye + way * ((-2.0 - eye.z) / way.z);
        let along = (point.x + 2.5) * 4.0;
        if way.z < 0.0 && (0.0..0.35).contains(&point.y) && (0.0..16.0).contains(&along) {
            sums[along as usize][0] += luminance(*light);
            sums[along as usize][1] += luminance(*paths);
        }
    }
    let ratios = sums.map(|[light, paths]| light / paths);
    let mean = ratios.iter().sum::<f32>() / 16.0;
    let strays = ratios.map(|ratio| (ratio - mean) * (ratio - mean));
    (strays.iter().sum::<f32>() / 16.0).sqrt() / mean
}

/// Verifies that a white room lit by the sun through its window holds the light paths find there as
/// soon as it settles, and as much where its walls come after its probes have settled without them.
/// It's as even along a wall's foot, whose probes start almost a cell off the wall.
///
/// The room's walls send light on some ten times. Its light was 0.58 of the paths' in the render
/// lab's room while each probe's updates only replaced what it held, and 1.4 of them after walls
/// that had loaded late.
///
/// Then with a curtain over its window, through which all of its light comes. Its light is held less
/// closely: probes 1 apart find 0.82 of the light of a source that large beside a wall, as of a
/// glowing panel in the curtain's place.
pub(crate) fn bounce_light_fills_a_sunlit_room_as_paths_do() {
    const SIZE: u32 = 96;
    let paint = |color: f32, roughness: f32, specular: f32| Material {
        base_color: Vec4::new(color, color, color, 1.0),
        workflow: metallic(0.0, roughness),
        specular,
        ..Material::default()
    };
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = look_at(
        Vec3::new(2.3, 1.5, 1.8),
        Vec3::new(-1.0, 1.1, -1.0),
        80.0,
        0.05,
    );
    // The walls are 0.86 and 0.95 cells of the finest probes off the nearest.
    let light = BounceLight { spacing: 0.917 };
    let channel = Some(ViewMode::Shading(Channel::BounceLight));
    let curtain = Material {
        double_sided: true,
        translucency: Some(Translucency {
            factor: 0.6,
            color: Vec3::splat(0.8),
            ..Translucency::default()
        }),
        ..paint(0.8, 1.0, 0.0)
    };
    for (name, walls, floor, curtain, slack) in [
        (
            "matte",
            paint(0.8, 1.0, 0.0),
            paint(0.4, 1.0, 0.0),
            None,
            0.15,
        ),
        (
            "glossy",
            paint(0.8, 0.9, 1.0),
            paint(0.4, 0.4, 1.0),
            None,
            0.15,
        ),
        (
            "curtained",
            paint(0.8, 1.0, 0.0),
            paint(0.4, 1.0, 0.0),
            Some(curtain),
            0.25,
        ),
    ] {
        let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
            return;
        };
        let mut stores = Stores {
            lights: vec![RenderLight {
                color: Vec3::splat(20.0),
                ..sun(Vec3::new(0.7, -0.6, -0.2), None)
            }],
            ..Stores::default()
        };
        // Under the open sky first: a floor in the sun, whose probes settle.
        let mut draws = Draws::default();
        draw_room(&mut stores, &mut draws, "floor", &floor);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let view = (viewport, viewpoint, &draws);
        let most = MAX_SETTLE_FRAMES;
        settle_bounce(&mut renderer, &mut stores, view, light, channel, most);
        draw_room(&mut stores, &mut draws, "walls", &walls);
        if let Some(curtain) = curtain {
            let square = model_square(&mut stores.meshes);
            let cloth = stores.materials.add(&curtain);
            let (materials, shaders) = (&stores.materials, &mut stores.shaders);
            let draw = MeshDraw::with_material(square, cloth, materials, shaders);
            let hung = Mat4::from_scale_rotation_translation(
                Vec3::new(1.6, 1.4, 1.0),
                Quat::from_rotation_y(math::to_radians(90.0)),
                Vec3::new(-2.6, 1.5, 0.0),
            );
            draws.push_draw(hung, &draw, 0);
        }
        let view = (viewport, viewpoint, &draws);
        let late = render_bounce_frames(
            &mut renderer,
            &mut stores,
            view,
            light,
            channel,
            1.0,
            MAX_SETTLE_FRAMES,
        );
        // Then all at once, as a frame without bounce light lets its probes go.
        let data = RenderData {
            bounce_light: None,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let (frames, first) = settle_bounce(&mut renderer, &mut stores, view, light, channel, most);
        let mut traced = traced_light(&mut renderer, &mut stores, view, 256, 32);
        let straight = traced_light(&mut renderer, &mut stores, view, 256, 0);
        for (all, straight) in traced.iter_mut().zip(straight) {
            *all -= straight;
        }
        let uneven = uneven_along_the_foot(viewpoint, SIZE, &first, &traced);
        let traced = mean_luminance(&traced);
        let [first, late] = [&first, &late].map(|light| mean_luminance(light) / traced);
        println!(
            "sunlit_room {name}: settled in {frames} frames at {first:.3} of paths', {late:.3} late, \
             {uneven:.3} uneven along a wall's foot"
        );
        assert!(
            (first - 1.0).abs() < slack && (late - 1.0).abs() < slack,
            "a {name} room holds {first:.3} of the paths' bounced light, and {late:.3} once its walls \
             came late"
        );
        assert!(
            uneven < 0.125,
            "a {name} room's light strays {uneven:.3} beside the paths' along a wall's foot"
        );
        shut_down(renderer);
    }
}

/// Verifies that ambient occlusion leaves a room of one brightness even, though its walls hide each other: a
/// closed gray room that glows bounces as much as it glows, as each wall sends on half of what comes.
/// Counting the walls' light gone where they hide it darkens the edges between them. What does hide light
/// still darkens: the floor at the foot of a black box, which sends none.
pub(crate) fn occlusion_keeps_an_even_rooms_edges_and_darkens_a_black_boxs_foot() {
    const SIZE: u32 = 96;
    let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores {
        ambient_occlusion: Some(AmbientOcclusion::default()),
        ..Stores::default()
    };
    let paint = |color: f32, glow: f32| Material {
        base_color: Vec4::new(color, color, color, 1.0),
        emissive: Vec3::splat(glow),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    let (low, high) = (Vec3::new(-1.5, 0.0, -1.5), Vec3::new(1.5, 2.4, 1.5));
    let black = [Vec3::new(-1.0, 0.0, -1.0), Vec3::new(-0.6, 0.4, -0.6)];
    let mut draws = Draws::default();
    for side in 0..6 {
        let mut bounds = [low - 0.2, high + 0.2];
        let axis = side / 2;
        // A slab past one of the room's planes.
        if side % 2 == 0 {
            bounds[1][axis] = low[axis];
        } else {
            bounds[0][axis] = high[axis];
        }
        let name = format!("side {side}");
        push_box(
            &mut stores,
            &mut draws,
            None,
            &name,
            bounds,
            &paint(0.5, 1.0),
        );
    }
    push_box(
        &mut stores,
        &mut draws,
        None,
        "black",
        black,
        &paint(0.0, 0.0),
    );
    let (viewport, fov) = (filling([SIZE, SIZE]), 45.0);
    let eye = Vec3::new(0.6, 1.6, 0.6);
    let viewpoint = look_at(eye, Vec3::new(-1.1, 0.4, -1.1), fov, 0.05);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let (view, light) = ((viewport, viewpoint, &draws), BounceLight { spacing: 0.5 });
    // With the frames below, 24 in all on lavapipe.
    nearly_settle_bounce(&mut renderer, &mut stores, view, light, None, 1.0, 8);
    // The occlusion takes the light that the view showed last, for as long as frames show a channel.
    let frames = unless_lavapipe(24, 8);
    render_bounce_frames(&mut renderer, &mut stores, view, light, None, 1.0, frames);
    let channel = Some(ViewMode::Shading(Channel::BounceLight));
    let lit = render_bounce_frames(
        &mut renderer,
        &mut stores,
        view,
        light,
        channel,
        1.0,
        frames,
    );
    // The light within 0.08 of the room's edges, as near the box's foot, and past 0.4 of either.
    let mut sums = [(0.0, 0); 3];
    for (at, light) in lit.iter().enumerate() {
        let pixel = Vec2::new((at as u32 % SIZE) as f32, (at as u32 / SIZE) as f32) + 0.5;
        let from_middle =
            (pixel / SIZE as f32 * 2.0 - 1.0) * math::libm::tanf(math::to_radians(fov) / 2.0);
        let way = viewpoint.rotation * Vec3::new(from_middle.x, -from_middle.y, -1.0);
        let point = eye + way * ((low - eye) / way).max((high - eye) / way).min_element();
        let (from, to) = ((black[0] - eye) / way, (black[1] - eye) / way);
        if from.min(to).max_element() < from.max(to).min_element() {
            continue;
        }
        let mut off = (point - low).min(high - point).abs().to_array();
        off.sort_by(f32::total_cmp);
        let off_box = (black[0] - point).max(point - black[1]).max_element();
        let place = if off_box < 0.08 && point.y < 0.01 {
            1
        } else if off[1] < 0.08 && off_box > 0.4 {
            0
        } else if off[1] > 0.4 && off_box > 0.4 {
            2
        } else {
            continue;
        };
        sums[place].0 += luminance(*light);
        sums[place].1 += 1;
    }
    let [edges, foot, middles] = sums.map(|(light, pixels)| light / pixels as f32);
    println!(
        "an even room under occlusion: {edges:.3} at its edges, {middles:.3} between, {foot:.3} by a black box"
    );
    assert!(
        (0.85..1.05).contains(&middles) && (edges / middles - 1.0).abs() < 0.1,
        "a room that glows evenly bounces {edges:.3} at its edges and {middles:.3} between them"
    );
    assert!(
        foot < 0.8 * middles,
        "the floor shows {foot:.3} at a black box's foot, and {middles:.3} away from it"
    );
    shut_down(renderer);
}

/// Verifies that a court open to the zenith takes the light of the sky it sees, not a share of the
/// whole sky's: under a bright horizon that its walls hide, its floor and walls match paths, the fog
/// between them shows what its open top sends, and metal shows the walls. Once a lid shuts it, metal
/// shows no sky.
pub(crate) fn bounce_light_takes_the_sky_a_court_sees() {
    const SIZE: u32 = 96;
    let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    // Rows of 11.25 degrees, from the zenith down: 1 as far as the walls hide none, then 4.
    let texture = sky_texture(&mut stores.textures, [32, 16], |_, y| match y {
        0..=3 => [1.0; 3],
        4..=7 => [4.0; 3],
        _ => [0.0; 3],
    });
    stores.sky = Some(SkyImage {
        texture,
        luminance: 1.0,
        rotation: 0.0,
    });
    // Black, so nothing bounces.
    let black = Material {
        base_color: Vec4::new(0.02, 0.02, 0.02, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    // The second is for what stands on its floor.
    let [mut draws, mut under] = [Draws::default(), Draws::default()];
    for (name, min, max) in [
        ("floor", [-2.5, -0.5, -2.5], [2.5, 0.0, 2.5]),
        ("back", [-2.5, 0.0, -2.5], [2.5, 6.0, -2.0]),
        ("front", [-2.5, 0.0, 2.0], [2.5, 6.0, 2.5]),
        ("left", [-2.5, 0.0, -2.0], [-2.0, 6.0, 2.0]),
        ("right", [2.0, 0.0, -2.0], [2.5, 6.0, 2.0]),
    ] {
        let bounds = [Vec3::from_array(min), Vec3::from_array(max)];
        push_box(&mut stores, &mut draws, None, name, bounds, &black);
        push_box(&mut stores, &mut under, None, name, bounds, &black);
    }
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = look_at(
        Vec3::new(1.6, 2.2, 1.6),
        Vec3::new(-0.8, 0.3, -1.2),
        70.0,
        0.05,
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let view = (viewport, viewpoint, &draws);
    let light = BounceLight { spacing: 1.0 };
    let most = MAX_SETTLE_FRAMES;
    let (_, lit) = settle_bounce(&mut renderer, &mut stores, view, light, None, most);
    let traced = traced_light(&mut renderer, &mut stores, view, 256, 8);
    let share = mean_luminance(&lit) / mean_luminance(&traced);
    println!("sky_of_a_court: {share:.3} of paths'");
    assert!(
        (share - 1.0).abs() < 0.12,
        "a court takes {share:.3} of the light paths find in it"
    );
    // The air between its walls scatters toward the eye what comes through its open top: the sum of
    // the phase function over it, seen from the eye. Fog this dense shows its light there alone.
    let g = 0.6;
    let fog = Fog {
        density: 8.0,
        falloff: 0.0,
        anisotropy: g,
        ..Fog::default()
    };
    let eye = Vec3::new(0.0, 2.5, 0.0);
    for (name, toward) in [
        ("along the ground", Vec3::NEG_Z),
        ("up", Vec3::new(0.0, 0.9, -0.43589)),
        ("down", Vec3::new(0.0, -0.5, -0.86603)),
    ] {
        let viewpoint = look_at(eye, eye + toward, 5.0, 0.05);
        let view = (viewport, viewpoint, &draws);
        let shown = fogged_light(&mut renderer, &mut stores, view, fog, None, 60);
        const ACROSS: usize = 64;
        let side = 4.0 / ACROSS as f32;
        let mut expected = 0.0;
        for i in 0..ACROSS * ACROSS {
            let [x, z] = [i % ACROSS, i / ACROSS].map(|i| (i as f32 + 0.5) * side - 2.0);
            let to = Vec3::new(x, 6.0, z) - eye;
            let away = to.length();
            let spread = 1.0 + g * g - 2.0 * g * toward.dot(to) / away;
            let phase = (1.0 - g * g) / (4.0 * PI * spread * spread.sqrt());
            expected += phase * side * side * to.y / (away * away * away);
        }
        let shown = mean_luminance(&shown);
        println!("fog_in_a_court {name}: {shown:.4}, expected {expected:.4}");
        assert!(
            (expected / 1.6..expected * 1.6).contains(&shown),
            "fog in a court shows {shown:.4} {name}, not {expected:.4}"
        );
    }
    // The sides of a metal block between them reflect the walls. The open sky over them is in no way of
    // the block's, though a hemisphere about any holds a part of it: by that it would show 0.13.
    let metal = Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.4),
        ..Material::default()
    };
    let mut parts = Draws::default();
    let bounds = [Vec3::new(-0.6, 3.1, -0.6), Vec3::new(0.6, 4.1, 0.6)];
    let outline = Some((&mut parts, 0));
    push_box(&mut stores, &mut draws, outline, "block", bounds, &metal);
    let beside = look_at(
        Vec3::new(1.7, 3.6, 1.7),
        Vec3::new(0.0, 3.6, 0.0),
        50.0,
        0.05,
    );
    let view = (viewport, beside, &draws);
    settle(&mut renderer, &mut stores, viewport, beside, &draws);
    settle(&mut renderer, &mut stores, viewport, beside, &parts);
    let (_, lit) = settle_bounce(&mut renderer, &mut stores, view, light, None, most);
    let traced = traced_light(&mut renderer, &mut stores, view, 256, 8);
    let inside = parts_inside(&mut renderer, &mut stores, (viewport, beside, &parts));
    let [shown, paths] = [&lit, &traced].map(|light| luminance(mean_over(light, &inside, &[0]).0));
    println!("metal_in_a_court: {shown:.4}, and paths' {paths:.4}");
    assert!(
        (shown - paths).abs() < 0.07,
        "metal in a court shows {shown:.4} of the sky, and paths {paths:.4}"
    );
    // Metal on its floor shows the sky over it, until a lid that comes later, farther off than the
    // probes there tell distances apart, hides it.
    let mut parts = Draws::default();
    let bounds = [Vec3::new(-1.2, 0.0, -1.2), Vec3::new(1.2, 0.4, 1.2)];
    let outline = Some((&mut parts, 0));
    push_box(&mut stores, &mut under, outline, "plate", bounds, &metal);
    let above = look_at(
        Vec3::new(0.0, 4.0, 0.9),
        Vec3::new(0.0, 0.4, 0.0),
        45.0,
        0.05,
    );
    settle(&mut renderer, &mut stores, viewport, above, &under);
    settle(&mut renderer, &mut stores, viewport, above, &parts);
    let inside = parts_inside(&mut renderer, &mut stores, (viewport, above, &parts));
    let view = (viewport, above, &under);
    let (_, open) = settle_bounce(&mut renderer, &mut stores, view, light, None, most);
    let bounds = [Vec3::new(-2.5, 6.0, -2.5), Vec3::new(2.5, 6.3, 2.5)];
    push_box(&mut stores, &mut under, None, "lid", bounds, &black);
    let view = (viewport, above, &under);
    let shut = render_bounce_frames(&mut renderer, &mut stores, view, light, None, 1.0, 60);
    let [open, shut] = [&open, &shut].map(|light| luminance(mean_over(light, &inside, &[0]).0));
    println!("metal_under_a_lid: {shut:.4}, and {open:.4} before it came");
    assert!(
        open > 0.2 && shut < 0.03 * open,
        "metal shows {shut:.4} of the sky under a lid, and {open:.4} before it came"
    );
    shut_down(renderer);
}

/// The light of `frames` frames of `view` in `fog` with bounce light and `reflections`.
fn fogged_light(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    fog: Fog,
    reflections: Option<Reflections>,
    frames: u32,
) -> Vec<Vec3> {
    let (viewport, viewpoint, draws) = view;
    renderer.read_light(true);
    for _ in 0..frames {
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            bounce_light: Some(BounceLight { spacing: 1.0 }),
            fog: Some(fog),
            reflections,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    }
    light_read(renderer)
}

/// Verifies that fog in a closed room takes its light from the room alone, however bright it is
/// outside.
///
/// - Under a sky of 3, where the walls emit 1 and the floor is a mirror, fog doesn't show: it takes
///   light from behind it and puts the same light back, seen straight and in the mirror. It would
///   show dark if the walls' light missed it, and bright if the sky lit what it or the mirror's rays
///   cross.
/// - Where the walls are black, so is the fog: none of the air that a sun lights behind the wall
///   ahead, 0.2 thick, shines through. The view is narrow, so that the few froxels across it all end
///   as far away as the wall.
pub(crate) fn bounce_light_hides_fog_in_a_room_as_bright_all_round() {
    const SIZE: [u32; 2] = [96, 64];
    let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
        return;
    };
    let mut stores = Stores::default();
    let texture = sky_texture(&mut stores.textures, [8, 4], |_, _| [1.0; 3]);
    let mut sun = sun(Vec3::new(0.3, -1.0, 0.8), Some(60.0));
    sun.color = Vec3::splat(100.0);
    let mirror = Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.0),
        ..Material::default()
    };
    // What the walls emit, the sky, the sun, half the room's width, its height, the view, and the
    // least and most the fog shows.
    let low = look_at(
        Vec3::new(0.3, 1.7, 1.5),
        Vec3::new(-0.2, 0.4, -10.0),
        70.0,
        0.05,
    );
    let high = look_at(
        Vec3::new(0.0, 6.0, -1.0),
        Vec3::new(0.0, 6.0, -10.0),
        12.0,
        0.05,
    );
    for (emits, sky, lights, x, y, viewpoint, least, most) in [
        (1.0, 3.0, vec![], 4.0, 4.0, low, 0.85, 1.15),
        (0.0, 0.0, vec![sun], 12.0, 12.0, high, 0.0, 0.01),
    ] {
        stores.sky = Some(SkyImage {
            texture,
            luminance: sky,
            rotation: 0.0,
        });
        stores.lights = lights;
        let wall = Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            emissive: Vec3::splat(emits),
            ..Material::default()
        };
        let mut draws = Draws::default();
        let out = 0.2;
        for (name, min, max, material) in [
            (
                "floor",
                [-x - out, -out, -10.2],
                [x + out, 0.0, 2.2],
                &mirror,
            ),
            ("roof", [-x - out, y, -10.2], [x + out, y + out, 2.2], &wall),
            ("back", [-x - out, 0.0, -10.2], [x + out, y, -10.0], &wall),
            ("front", [-x - out, 0.0, 2.0], [x + out, y, 2.2], &wall),
            ("left", [-x - out, 0.0, -10.0], [-x, y, 2.0], &wall),
            ("right", [x, 0.0, -10.0], [x + out, y, 2.0], &wall),
        ] {
            let bounds = [Vec3::from_array(min), Vec3::from_array(max)];
            push_box(&mut stores, &mut draws, None, name, bounds, material);
        }
        let viewport = filling(SIZE);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let view = (viewport, viewpoint, &draws);
        let light = BounceLight { spacing: 1.0 };
        let frames = MAX_SETTLE_FRAMES;
        settle_bounce(&mut renderer, &mut stores, view, light, None, frames);
        let fog = Fog {
            density: 0.15,
            falloff: 0.0,
            ..Fog::default()
        };
        let reflections = Some(Reflections {
            ray_traced: false,
            ..Reflections::default()
        });
        let shown = fogged_light(&mut renderer, &mut stores, view, fog, reflections, 24);
        let (dark, bright) = (shown.iter().map(|light| luminance(*light)))
            .fold((f32::MAX, 0.0_f32), |(dark, bright), light| {
                (dark.min(light), bright.max(light))
            });
        println!("fog_in_a_closed_room of {emits}: {dark:.4} to {bright:.4}");
        assert!(
            dark >= least && bright <= most,
            "a room of {emits} all round shows {dark:.4} to {bright:.4} in fog"
        );
    }
    shut_down(renderer);
}

/// Verifies that a lit particle shows its color times the mean light that reaches it from all around,
/// exposed, by what the same particles show unlit, which is their color.
///
/// - Under a black slab, a sun that shines straight down lights only the puff that isn't under it, by
///   its illuminance over 4π. A lamp lights the one two units off, and not the ones past its range.
/// - A lamp inside a puff, wherever it stands, lights it by at most its mean over a ball as large.
/// - Without lights or a sky they show their color, as unlit.
/// - In a closed room whose walls emit 1, under a sky of 3, they show their color, as unlit: bounce
///   light's probes bring them the walls' light, and none of the sky's.
pub(crate) fn lit_particles_show_the_light_that_reaches_them() {
    const SIZE: [u32; 2] = [96, 64];
    const EXPOSURE: f32 = 0.5;
    let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
        return;
    };
    let mut stores = Stores::default();
    let viewport = filling(SIZE);
    let viewpoint = look_at(
        Vec3::new(0.0, 2.0, 1.5),
        Vec3::new(0.0, 2.0, -10.0),
        38.0,
        0.05,
    );
    let places = [-1.8, 0.6, 2.0].map(|x| Vec3::new(x, 2.0, -4.0));
    // Black boxes that emit `emits`, and a puff of `color` at each place, born as each frame draws.
    let drawn =
        |stores: &mut Stores, boxes: &[([f32; 3], [f32; 3])], emits: f32, color: f32, lit| {
            let wall = Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: metallic(0.0, 1.0),
                specular: 0.0,
                emissive: Vec3::splat(emits),
                ..Material::default()
            };
            let mut draws = Draws::default();
            for &(min, max) in boxes {
                let bounds = [Vec3::from_array(min), Vec3::from_array(max)];
                push_box(stores, &mut draws, None, "wall", bounds, &wall);
            }
            for (id, &place) in (1..).zip(&places) {
                let at = Mat4::from_translation(place);
                draws.push_particles(Particles {
                    id,
                    fresh: true,
                    most: 1,
                    now: 1.0,
                    tick: 1.0 / 64.0,
                    births: Births {
                        count: 1,
                        ..Births::none(at)
                    },
                    bursts: Bursts::none(at),
                    emission: Emission {
                        shape: EmitterShape::Point,
                        speed: [0.0; 2],
                        lifetime: [10.0; 2],
                        spin: [0.0; 2],
                        acceleration: Vec3::ZERO,
                        drag: 0.0,
                        size: [0.4; 2],
                        color: [Vec3::splat(color).extend(1.0); 2],
                        texture: None,
                        cells: [1, 1],
                        additive: false,
                        lit,
                        stretch: 0.0,
                        softness: 0.0,
                    },
                });
            }
            draws
        };

    let slab = [([0.0, 4.0, -12.0], [12.0, 4.2, 4.0])];
    let mut above = sun(Vec3::NEG_Y, Some(60.0));
    above.color = Vec3::new(20.0, 10.0, 5.0);
    let lamp = RenderLight {
        kind: RenderLightKind::Point,
        position: places[2] + 2.0 * Vec3::X,
        color: Vec3::new(16.0, 32.0, 64.0),
        range: Some(3.0),
        shadow_distance: None,
        ..above
    };
    stores.lights = vec![above, lamp];
    renderer.read_light(true);
    let shown = |renderer: &mut Renderer, stores: &mut Stores, draws: &Draws| {
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            exposure: EXPOSURE,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        light_read(renderer)
    };
    // Each puff is in a third of the view, on black.
    let puff = |light: &[Vec3], i: usize| -> Vec3 {
        let (across, third) = (SIZE[0] as usize, SIZE[0] as usize / 3);
        (light.iter().enumerate())
            .filter(|(at, _)| (at % across) / third == i)
            .map(|(_, light)| *light)
            .sum()
    };
    let [unlit, lit] = [false, true].map(|lit| {
        let draws = drawn(&mut stores, &slab, 0.0, 1.0, lit);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        shown(&mut renderer, &mut stores, &draws)
    });
    // The lamp's light eases to 0 at its range, by the fourth power of the share of the way there.
    let at_two = lamp.color * ((1.0 - 16.0 / 81.0) / 4.0);
    for (i, light) in [above.color, Vec3::ZERO, at_two].into_iter().enumerate() {
        let expected = light * (EXPOSURE / (4.0 * PI));
        let color = puff(&unlit, i);
        assert!(color.min_element() > 5.0, "puff {i} unlit: {color}");
        let shown = puff(&lit, i) / color;
        println!("lit_particles: puff {i} shows {shown:.4}, of {expected:.4}");
        assert!(
            (shown - expected).abs().max_element() <= 0.04 * expected.max_element() + 0.001,
            "puff {i} shows {shown} of the {expected} that reaches it"
        );
    }

    // The points a puff is lit at are 0.1 of its middle across and up, turned some way: over a
    // quarter turn, a lamp comes to within 0.014 of one.
    let draws = drawn(&mut stores, &slab, 0.0, 1.0, true);
    let brightest = (0..8_u8)
        .map(|step| {
            let (y, x) = math::libm::sincosf(f32::from(step) * PI / 16.0);
            let position = places[2] + 0.1 * SQRT_2 * Vec3::new(x, y, 0.0);
            stores.lights = vec![RenderLight { position, ..lamp }];
            let lit = shown(&mut renderer, &mut stores, &draws);
            (puff(&lit, 2) / puff(&unlit, 2)).x
        })
        .fold(0.0, f32::max);
    // Light by the inverse square is 3 / r² in the mean over a ball of radius r round the lamp.
    let mean = lamp.color.x * (3.0 / (0.2 * 0.2)) * EXPOSURE / (4.0 * PI);
    println!("lit_particles: a lamp inside shows {brightest:.1}, of at most {mean:.1}");
    assert!(
        (0.1 * mean..=mean).contains(&brightest),
        "a lamp inside a puff lights it {brightest}, of at most {mean}"
    );

    stores.lights = vec![];
    let lit = shown(&mut renderer, &mut stores, &draws);
    let most = (unlit.iter().zip(&lit))
        .map(|(unlit, lit)| (*lit - *unlit).abs().max_element())
        .fold(0.0, f32::max);
    assert!(most <= 0.001, "without lights, {most} off its color");

    let texture = sky_texture(&mut stores.textures, [8, 4], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture,
        luminance: 3.0,
        rotation: 0.0,
    });
    stores.lights = vec![];
    let room = [
        ([-4.2, -0.2, -10.2], [4.2, 0.0, 2.2]),
        ([-4.2, 4.0, -10.2], [4.2, 4.2, 2.2]),
        ([-4.2, 0.0, -10.2], [4.2, 4.0, -10.0]),
        ([-4.2, 0.0, 2.0], [4.2, 4.0, 2.2]),
        ([-4.2, 0.0, -10.0], [-4.0, 4.0, 2.0]),
        ([4.0, 0.0, -10.0], [4.2, 4.0, 2.0]),
    ];
    // What emits and what's unlit show as they are, whatever the exposure.
    let [unlit, lit] = [(EXPOSURE * 0.5, false), (0.5, true)].map(|(color, lit)| {
        let draws = drawn(&mut stores, &room, EXPOSURE, color, lit);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let (_, light) = nearly_settle_bounce(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            BounceLight { spacing: 1.0 },
            None,
            EXPOSURE,
            // Bounce light changes nothing in the unlit view.
            if lit { 10 } else { 1 },
        );
        light
    });
    let darkest = (unlit.iter()).fold(f32::MAX, |least, light| least.min(light.x));
    let most = (unlit.iter().zip(&lit))
        .map(|(unlit, lit)| (*lit - *unlit).abs().max_element())
        .fold(0.0, f32::max);
    println!("lit_particles: in a room of {EXPOSURE}, at least {darkest:.4}, off by {most:.4}");
    assert!(
        darkest < 0.6 * EXPOSURE,
        "the puffs hide the walls: {darkest}"
    );
    assert!(most <= 0.1 * EXPOSURE, "a room lights them {most} off");
    shut_down(renderer);
}

/// Verifies that fog shows its own light as soon as what hid it leaves, not the light where that stood,
/// which would trail behind whatever moves.
///
/// A panel under a roof fills the view, in the roof's shade, and hides air that the sun lights past the
/// roof. In the first frame without it, the view is as bright as many frames later.
pub(crate) fn bounce_light_fogs_at_once_what_something_hid() {
    const SIZE: [u32; 2] = [96, 64];
    let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
        return;
    };
    let mut stores = Stores::default();
    let mut sun = sun(Vec3::new(0.02, -1.0, 0.01), Some(60.0));
    sun.color = Vec3::splat(8.0);
    stores.lights = vec![sun];
    // Black, so nothing bounces.
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    let [mut open, mut hidden] = [Draws::default(), Draws::default()];
    for (name, min, max, stays) in [
        ("floor", [-20.0, -0.2, -25.0], [20.0, 0.0, 3.0], true),
        ("back", [-20.0, 0.0, -25.0], [20.0, 12.0, -24.8], true),
        ("roof", [-6.0, 4.0, -4.0], [6.0, 4.2, 3.0], true),
        ("panel", [-3.0, 0.0, -2.2], [3.0, 4.0, -2.0], false),
    ] {
        let bounds = [Vec3::from_array(min), Vec3::from_array(max)];
        push_box(&mut stores, &mut hidden, None, name, bounds, &black);
        if stays {
            push_box(&mut stores, &mut open, None, name, bounds, &black);
        }
    }
    let viewport = filling(SIZE);
    let viewpoint = look_at(
        Vec3::new(0.0, 2.0, 0.0),
        Vec3::new(0.0, 2.0, -10.0),
        40.0,
        0.05,
    );
    for draws in [&open, &hidden] {
        settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    }
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let [hides, clears] = [24, 40].map(|frames| unless_lavapipe(frames, 10));
    let shows = [(&hidden, hides), (&open, 1), (&open, clears)];
    let [behind, first, later] = shows.map(|(draws, frames)| {
        let view = (viewport, viewpoint, draws);
        let shown = fogged_light(&mut renderer, &mut stores, view, fog, None, frames);
        mean_luminance(&shown)
    });
    println!("fog_something_hid: {behind:.4}, then {first:.4} at once and {later:.4} later");
    assert!(
        behind < 0.1 * later && (first / later - 1.0).abs() < 0.1,
        "fog shows {first:.4} once a panel that showed {behind:.4} leaves, and {later:.4} later"
    );
    shut_down(renderer);
}

/// How unevenly `light` differs from `other`: the spread of the ratio of their squares of 8 by 8 pixels
/// that aren't black, in pictures `size` pixels wide, over its mean.
fn uneven_beside(size: u32, light: &[Vec3], other: &[Vec3]) -> f32 {
    let squares = |light: &[Vec3]| {
        let mut sums = vec![0.0; (size / 8 * (size / 8)) as usize];
        for (at, light) in (0..).zip(light) {
            let [x, y] = [at % size / 8, at / size / 8];
            sums[(y * (size / 8) + x) as usize] += luminance(*light);
        }
        sums
    };
    let ratios: Vec<f32> = (squares(light).iter())
        .zip(squares(other))
        .filter(|&(_, other)| other > 0.0)
        .map(|(light, other)| light / other)
        .collect();
    let mean = ratios.iter().sum::<f32>() / ratios.len() as f32;
    let strays = ratios.iter().map(|ratio| (ratio - mean) * (ratio - mean));
    (strays.sum::<f32>() / ratios.len() as f32).sqrt() / mean
}

/// Verifies that a sunlit room follows a lamp that turns on, within 5% of its settled light in `FRAMES`,
/// and one that dims, within 5% in twice as many, where it was 17% off.
/// The room starts over once first, when the last image that was still being decoded has come.
///
/// While a lamp that lights nothing there flickers, the room's light stays even. It was 15% uneven while
/// probes started over by one update's rays, because few of those find a small patch of sun. So it does
/// while the lamp in the room flickers.
///
/// Then a shutter among the scene's instances slides over the room's window, and the sun's light has gone 60
/// frames after it stops, where a third was left after 200 while probes looked only for meshes that loaded.
/// It goes again, and most of the light is back as soon. Then one that's drawn for each frame alone closes,
/// which nothing tells the probes: they find it by their own rays, and most of the sun's light has left in
/// 200 frames. It took some 2,000 while all of a cascade's probes updated as often.
///
/// Last, a screen on the wall comes on, by a write into its texture. It lights the dark room as brightly 40
/// frames later as it does in the end, where half of its light had yet to come after 200.
pub(crate) fn bounce_light_follows_a_light_that_turns_on() {
    const SIZE: u32 = 96;
    const FRAMES: u32 = 60;
    let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores {
        lights: vec![RenderLight {
            color: Vec3::splat(2.0),
            ..sun(Vec3::new(0.7, -0.6, -0.2), None)
        }],
        ..Stores::default()
    };
    let paint = Material {
        base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    let mut draws = Draws::default();
    draw_room(&mut stores, &mut draws, "floor", &paint);
    draw_room(&mut stores, &mut draws, "walls", &paint);
    let square = model_square(&mut stores.meshes);
    let board = stores.materials.add(&Material {
        double_sided: true,
        ..paint
    });
    let board = MeshDraw::with_material(square, board, &stores.materials, &mut stores.shaders);
    let shutter = |z: f32| {
        let size = Vec3::new(1.6, 1.4, 1.0);
        let turned = Quat::from_rotation_y(FRAC_PI_2);
        Mat4::from_scale_rotation_translation(size, turned, Vec3::new(-2.75, 1.5, z))
    };
    let black = [0, 0, 0, 255];
    let screen = (stores.textures.add_written("screen", [1, 1], &black)).expect("a texture");
    let glass = stores.materials.add(&Material {
        emissive: Vec3::splat(3.0),
        emissive_texture: Sampled::of(screen),
        ..paint
    });
    let glass = MeshDraw::with_material(square, glass, &stores.materials, &mut stores.shaders);
    let on_wall = Mat4::from_scale_rotation_translation(
        Vec3::new(1.0, 0.7, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.5, 1.6, -1.95),
    );
    stores.scene.set(0, on_wall, &glass, 1);
    stores.scene.set(1, shutter(3.0), &board, 2);
    draws.draw_scene();
    let mark = draws.mark();
    draws.push_draw(shutter(4.0), &board, 0);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = look_at(
        Vec3::new(2.3, 1.5, 1.8),
        Vec3::new(-1.0, 1.1, -1.0),
        80.0,
        0.05,
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let view = (viewport, viewpoint, &draws);
    let light = BounceLight { spacing: 1.0 };
    let channel = Some(ViewMode::Shading(Channel::BounceLight));
    let most = MAX_SETTLE_FRAMES;
    renderer.expect_assets(true);
    settle_bounce(&mut renderer, &mut stores, view, light, channel, most);
    renderer.expect_assets(false);
    render_bounce_frames(&mut renderer, &mut stores, view, light, channel, 1.0, 1);
    assert!(
        renderer.bounce_light_settling(),
        "light starts over once all has come"
    );
    settle_bounce(&mut renderer, &mut stores, view, light, channel, most);
    let lamp = |position: Vec3, color: f32, range: f32| RenderLight {
        kind: RenderLightKind::Point,
        position,
        direction: Vec3::NEG_Y,
        color: Vec3::splat(color),
        range: Some(range),
        shadow_distance: None,
        size: 0.0,
    };

    stores.lights.push(lamp(Vec3::new(0.0, 9.0, 0.0), 1.0, 2.0));
    let drawn = |renderer: &mut Renderer, stores: &mut Stores, frames| {
        render_bounce_frames(renderer, stores, view, light, channel, 1.0, frames)
    };
    let dark = drawn(&mut renderer, &mut stores, FRAMES);
    let mut uneven = 0.0f32;
    for frame in 0..2 * FRAMES {
        stores.lights[1].color = Vec3::splat(1.0 + (frame % 7) as f32);
        let flickers = drawn(&mut renderer, &mut stores, 1);
        uneven = uneven.max(uneven_beside(SIZE, &flickers, &dark));
    }
    println!("lamp_outside: the room's light strays {uneven:.4}");

    stores.lights[1] = lamp(Vec3::new(0.0, 1.8, 0.0), 12.0, 12.0);
    let mut lit = Vec::new();
    let mut after = 0;
    for frames in [FRAMES, 400] {
        after += frames;
        let on = drawn(&mut renderer, &mut stores, frames);
        lit.push(mean_luminance(&on));
        println!(
            "lamp_on: {} after {after} frames, from {}",
            lit[lit.len() - 1],
            mean_luminance(&dark)
        );
    }
    stores.lights[1].color *= 0.85;
    let steady = drawn(&mut renderer, &mut stores, 2 * FRAMES);
    let dims = mean_luminance(&steady);
    // What it lights by adds to the sun's.
    let dimmed = 0.15 * mean_luminance(&dark) + 0.85 * lit[1];
    let dims_off = dims / dimmed - 1.0;
    println!("lamp_dims: {dims} after {} frames, of {dimmed}", 2 * FRAMES);
    let torch = stores.lights[1].color;
    let mut wavers = 0.0f32;
    for frame in 0..FRAMES {
        stores.lights[1].color = torch * (0.85 + 0.05 * (frame % 7) as f32);
        let flickers = drawn(&mut renderer, &mut stores, 1);
        wavers = wavers.max(uneven_beside(SIZE, &flickers, &steady));
    }
    println!("lamp_flickers: the room's light strays {wavers:.4}");
    stores.lights.pop();
    let open = mean_luminance(&drawn(&mut renderer, &mut stores, 200));
    for step in 1..=10 {
        let at = shutter(3.0 - 0.3 * step as f32);
        stores.scene.set(1, at, &board, 2);
        drawn(&mut renderer, &mut stores, 1);
    }
    let slid = mean_luminance(&drawn(&mut renderer, &mut stores, 60)) / open;
    stores.scene.remove(1);
    let gone = mean_luminance(&drawn(&mut renderer, &mut stores, 60)) / open;
    println!("shutter: {slid:.3} of the light is left as it stops, and {gone:.3} back as it goes");
    drawn(&mut renderer, &mut stores, 200);
    draws.take_back(mark);
    draws.push_draw(shutter(0.0), &board, 0);
    let view = (viewport, viewpoint, &draws);
    let shut = render_bounce_frames(&mut renderer, &mut stores, view, light, channel, 1.0, 200);
    let shut = mean_luminance(&shut) / open;
    println!("shutter: {shut:.3} of the light is left after 200 frames");
    let bright = [255; 4];
    stores.textures.write(screen, [0, 0], [1, 1], &bright);
    let [soon, late] = [40, 160].map(|frames| {
        let (renderer, stores) = (&mut renderer, &mut stores);
        mean_luminance(&render_bounce_frames(
            renderer, stores, view, light, channel, 1.0, frames,
        ))
    });
    println!("screen: {soon:.4} after 40 frames, of {late:.4}");
    assert!(
        lit[1] > 2.0 * mean_luminance(&dark),
        "the lamp hardly lights the room"
    );
    let off = lit[0] / lit[1] - 1.0;
    assert!(
        off.abs() < 0.05,
        "{:.1}% off its light {FRAMES} frames after the lamp turned on",
        100.0 * off
    );
    assert!(
        dims_off.abs() < 0.05,
        "{:.1}% off its light {} frames after the lamp dimmed",
        100.0 * dims_off,
        2 * FRAMES
    );
    assert!(
        uneven < 0.05,
        "the room's light strays {uneven:.3} while a lamp outside it flickers"
    );
    assert!(
        wavers < 0.02,
        "the room's light strays {wavers:.3} while its lamp flickers"
    );
    assert!(
        slid < 0.15 && gone > 0.75,
        "{slid:.2} of the sun's light is left as a shutter stops, and {gone:.2} is back as it goes"
    );
    assert!(
        soon > 0.9 * late && late > 2.0 * open,
        "a screen lights the room by {soon:.4} at first, and {late:.4} later"
    );
    assert!(
        shut < 0.5,
        "{shut:.2} of the sun's light is left 200 frames after a shutter closed"
    );
    shut_down(renderer);
}

/// Verifies probes that scroll into view fade in smoothly without 1-pass emitter splotches.
///
/// Slides the camera past a row of small saturated emitters so cascades 0 and 1 scroll several
/// cells, then holds for 30 frames in `Channel::BounceLight`. Without `probe_maturity`, newly
/// entered probes show their `age = 1..=6` single-pass emitter noise (p99 ~14.6 queried, ~17.9
/// walked); with maturity fade-in, consecutive held frames stay below 10 sRGB levels at p99.
///
/// Then the view jumps back within the probes, and cuts on, and they keep their light. The first frame of
/// probes that start over is 96% off it.
pub(crate) fn bounce_light_scrolled_in_probes_fade_in() {
    const SIZE: [u32; 2] = [128, 96];
    let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
        return;
    };
    let mut stores = Stores::default();
    let mut draws = Draws::default();
    let matte = |color: Vec3| Material {
        base_color: color.extend(1.0),
        workflow: metallic(0.0, 0.9),
        specular: 0.0,
        ..Material::default()
    };
    let glowing = |color: Vec3| Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 1.0),
        emissive: color,
        ..Material::default()
    };
    let white = matte(Vec3::splat(0.75));
    push_box(
        &mut stores,
        &mut draws,
        None,
        "floor",
        [Vec3::new(-12.0, -0.2, -6.0), Vec3::new(12.0, 0.0, 2.0)],
        &white,
    );
    push_box(
        &mut stores,
        &mut draws,
        None,
        "back wall",
        [Vec3::new(-12.0, 0.0, -6.2), Vec3::new(12.0, 3.0, -6.0)],
        &white,
    );
    // Small saturated emitters along the wall, whose emitter samples vary most.
    let colors = [Vec3::X, Vec3::Y, Vec3::Z, Vec3::new(1.0, 0.2, 1.0)];
    for i in 0..12 {
        let x = -11.0 + 2.0 * i as f32;
        let at = Vec3::new(x, 2.2, -5.0);
        let glow = glowing(60.0 * colors[i % colors.len()]);
        push_box(
            &mut stores,
            &mut draws,
            None,
            "emitter",
            [at - Vec3::splat(0.05), at + Vec3::splat(0.05)],
            &glow,
        );
    }
    let viewport = filling(SIZE);
    let viewpoint = |x: f32| look_at(Vec3::new(x, 1.4, 1.5), Vec3::new(x, 1.0, -6.0), 60.0, 0.05);
    let start = viewpoint(-6.0);
    settle(&mut renderer, &mut stores, viewport, start, &draws);
    let light = BounceLight { spacing: 0.25 };
    let bounce = Some(ViewMode::Shading(Channel::BounceLight));
    settle_bounce(
        &mut renderer,
        &mut stores,
        (viewport, start, &draws),
        light,
        bounce,
        MAX_SETTLE_FRAMES,
    );
    // The camera slides right 0.1 a frame for 60 frames, then holds for 30.
    renderer.read_light(true);
    let mut frames = Vec::new();
    for step in 1..=90 {
        let x = -6.0 + 0.1 * step.min(60) as f32;
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            bounce_light: Some(light),
            view_mode: bounce,
            ..stores.data(viewport, viewpoint(x), &draws)
        };
        render_without_ui(&mut renderer, data);
        frames.push(light_read(&renderer));
    }
    let held: Vec<_> = frames[60..]
        .windows(2)
        .map(|pair| srgb_delta_stats(&pair[0], &pair[1]))
        .collect();
    let worst_held_p99 = held.iter().map(|s| s.1).fold(0.0f32, f32::max);
    let worst_held_max = held.iter().map(|s| s.2).fold(0.0f32, f32::max);
    let settled = &frames[89];
    assert_all_finite(settled, "scrolled_in settled");
    let settled_mean = settled.iter().copied().map(luminance).sum::<f32>() / settled.len() as f32;
    let off: Vec<_> = frames[60..]
        .iter()
        .map(|f| srgb_delta_stats(f, settled))
        .collect();
    let worst_off_p99 = off.iter().map(|s| s.1).fold(0.0f32, f32::max);
    let worst_off_max = off.iter().map(|s| s.2).fold(0.0f32, f32::max);
    println!(
        "scrolled_in: settled_mean={settled_mean:.4}; worst_held p99={worst_held_p99:.2} \
         max={worst_held_max:.2}; worst_vs_last p99={worst_off_p99:.2} max={worst_off_max:.2}"
    );
    assert!(
        settled_mean > 0.01,
        "scrolled-in scene should have bounce light: mean={settled_mean:.4}"
    );
    // Over eight seeds of the rays' random numbers, it's 6.2 to 8.4.
    assert!(
        worst_held_p99 <= 10.0,
        "scrolled-in probes popped between consecutive held frames: worst p99={worst_held_p99:.2} \
         sRGB levels (max={worst_held_max:.2})"
    );
    // Back 5 units at once, to where the slide's tenth frame saw from, and to its end again.
    for (how, x, before) in [("jump", -5.0, &frames[9]), ("cut", 0.0, &frames[89])] {
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            bounce_light: Some(light),
            view_mode: bounce,
            jumped: how == "jump",
            cut: how == "cut",
            ..stores.data(viewport, viewpoint(x), &draws)
        };
        render_without_ui(&mut renderer, data);
        let shown = light_read(&renderer);
        let apart = shown
            .iter()
            .zip(before)
            .map(|(a, b)| (luminance(*a) - luminance(*b)).abs());
        let off = apart.sum::<f32>() / before.iter().copied().map(luminance).sum::<f32>();
        println!(
            "scrolled_in: the first frame after a {how} is {:.1}% off",
            100.0 * off
        );
        assert!(
            off < 0.2,
            "the first frame after a {how} is {:.0}% off its light, so its probes started over",
            100.0 * off
        );
    }
    shut_down(renderer);
}

/// Verifies a thick single-sided slab neither leaks light into a dark room nor blots the lit side.
///
/// A bevel at the slab's foot in the dark room faces the floor, under which the sky is bright.
pub(crate) fn bounce_light_single_sided_slab_neither_blots_nor_leaks() {
    const SIZE: [u32; 2] = [128, 96];
    let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
        return;
    };
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, y| {
        if y < 2 {
            [0.8, 0.85, 0.95]
        } else {
            [0.5, 0.5, 0.5]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        color: Vec3::splat(6.0),
        ..sun(Vec3::new(-0.75, -0.6, -0.25), None)
    }];

    // Strictly single-sided opaque matte material (`double_sided: false`).
    let single_sided = Material {
        base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
        workflow: metallic(0.0, 0.95),
        specular: 0.0,
        double_sided: false,
        ..Material::default()
    };
    let mut draws = Draws::default();
    let mut parts = Draws::default();

    // Floor spanning both the sealed dark room (x in [-3.5, -0.15]) and bright sunlit exterior (x > 0.35).
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 0)),
        "floor",
        [Vec3::new(-4.0, -0.3, -3.0), Vec3::new(6.0, 0.0, 3.0)],
        &single_sided,
    );
    // Thick opaque single-sided separating slab spanning x in [-0.15, 0.35].
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 1)),
        "separating slab",
        [Vec3::new(-0.15, 0.0, -3.0), Vec3::new(0.35, 2.5, 3.0)],
        &single_sided,
    );
    // Watertight thick single-sided walls sealing the dark room (x in [-3.5, -0.15], y in [0, 2.5], z in [-2.5, 2.5]).
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 2)),
        "dark ceiling",
        [Vec3::new(-4.0, 2.5, -3.0), Vec3::new(0.35, 2.8, 3.0)],
        &single_sided,
    );
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 3)),
        "dark far wall",
        [Vec3::new(-4.0, 0.0, -3.0), Vec3::new(-3.5, 2.5, 3.0)],
        &single_sided,
    );
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 4)),
        "dark back wall",
        [Vec3::new(-3.5, 0.0, -3.0), Vec3::new(-0.15, 2.5, -2.5)],
        &single_sided,
    );
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 5)),
        "dark front wall",
        [Vec3::new(-3.5, 0.0, 2.5), Vec3::new(-0.15, 2.5, 3.0)],
        &single_sided,
    );

    let bevel = [
        Vec3::new(-0.17, 0.0, -2.4),
        Vec3::new(-0.17, 0.0, 2.4),
        Vec3::new(-0.16, 0.06, 2.4),
        Vec3::new(-0.16, 0.06, -2.4),
    ];
    let mut bevel = flat([(&bevel, &[Vec2::ZERO; 4])].into_iter());
    for vertex in &mut bevel {
        vertex.normal = Vec3::NEG_Y;
    }
    draw_triangles(&mut stores, &mut draws, "bevel", &bevel, &single_sided);

    let viewport = filling(SIZE);
    let dark_view = look_at(
        Vec3::new(-2.8, 1.3, 1.7),
        Vec3::new(-0.15, 0.9, -0.2),
        65.0,
        0.05,
    );
    let bright_view = look_at(
        Vec3::new(3.2, 1.35, 1.4),
        Vec3::new(0.35, 1.05, 0.0),
        60.0,
        0.05,
    );
    settle(&mut renderer, &mut stores, viewport, dark_view, &draws);
    settle(&mut renderer, &mut stores, viewport, dark_view, &parts);

    let light = BounceLight { spacing: 0.5 };
    // 1. Sealed dark side: inspect SkyLight (sky visibility + bounce indirect) with zero direct lights
    //    able to enter (also check full lit shading without shadow maps using Channel::SkyLight, which
    //    includes both sky visibility AND indirect bounce).
    let (dark_frames, dark_sky_and_bounce) = settle_bounce(
        &mut renderer,
        &mut stores,
        (viewport, dark_view, &draws),
        light,
        Some(ViewMode::Shading(Channel::SkyLight)),
        MAX_SETTLE_FRAMES,
    );
    assert_all_finite(&dark_sky_and_bounce, "single-sided dark room");
    let dark_inside = parts_inside(&mut renderer, &mut stores, (viewport, dark_view, &parts));
    let (dark_slab_mean, dark_slab_px) = mean_over(&dark_sky_and_bounce, &dark_inside, &[1]);
    let (dark_floor_mean, dark_floor_px) = mean_over(&dark_sky_and_bounce, &dark_inside, &[0]);
    let dark_max = dark_sky_and_bounce
        .iter()
        .copied()
        .map(luminance)
        .fold(0.0f32, f32::max);
    println!(
        "single_sided_slab (dark): settled in {dark_frames}f; dark_slab={dark_slab_mean} \
         ({dark_slab_px} px), dark_floor={dark_floor_mean} ({dark_floor_px} px), \
         max_lum={dark_max:.5}"
    );
    assert!(
        dark_slab_px >= 200 && dark_floor_px >= 200,
        "dark room floor ({dark_floor_px}) and slab ({dark_slab_px}) visible"
    );
    assert!(
        luminance(dark_slab_mean) < 0.01 && luminance(dark_floor_mean) < 0.01 && dark_max < 0.03,
        "sun/sky leaked through single-sided slab into sealed dark room: slab={dark_slab_mean}, \
         floor={dark_floor_mean}, max={dark_max:.4}"
    );

    // 2. Bright sunlit side: cut there, with new probes, as drawing the parts let the others go. Inspect
    //    Channel::BounceLight on the slab's sunlit face (x = 0.35) for backface dark blotches.
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            cut: true,
            bounce_light: Some(light),
            view_mode: Some(ViewMode::Shading(Channel::BounceLight)),
            ..stores.data(viewport, bright_view, &draws)
        },
    );
    let (bright_frames, bright_bounce) = settle_bounce(
        &mut renderer,
        &mut stores,
        (viewport, bright_view, &draws),
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        MAX_SETTLE_FRAMES,
    );
    assert_all_finite(&bright_bounce, "single-sided bright side");
    let bright_inside = parts_inside(&mut renderer, &mut stores, (viewport, bright_view, &parts));
    let (bright_slab_mean, bright_slab_px) = mean_over(&bright_bounce, &bright_inside, &[1]);
    let bright_slab_lum = luminance(bright_slab_mean);
    let bright_slab_min = bright_bounce
        .iter()
        .zip(&bright_inside)
        .filter(|(_, p)| **p == 1)
        .map(|(c, _)| luminance(*c))
        .fold(f32::INFINITY, f32::min);
    println!(
        "single_sided_slab (bright): settled in {bright_frames}f; bright_slab_lum={bright_slab_lum:.4}, \
         min_lum={bright_slab_min:.4}, ratio={:.2} ({bright_slab_px} px)",
        bright_slab_min / bright_slab_lum.max(1e-6)
    );
    assert!(
        bright_slab_px >= 200,
        "bright slab face visible: {bright_slab_px}"
    );
    assert!(
        bright_slab_lum > 0.15,
        "bright sunlit slab face should receive healthy indirect bounce from sunlit floor: \
         {bright_slab_mean}"
    );
    assert!(
        bright_slab_min > bright_slab_lum * 0.35,
        "dark backface blotch detected on bright side of single-sided slab: \
         min={bright_slab_min:.4} vs mean={bright_slab_lum:.4}"
    );

    shut_down(renderer);
}

/// Verifies a steep normal-mapped wall receives smooth bounce light without dark normal-bias stripes.
pub(crate) fn bounce_light_normal_mapped_wall_no_dark_bias_artifacts() {
    const SIZE: u32 = 128;
    let Some(mut renderer) = bounce_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores {
        lights: vec![
            RenderLight {
                kind: RenderLightKind::Point,
                position: Vec3::new(-1.3, 1.3, 0.2),
                direction: Vec3::NEG_Y,
                color: Vec3::splat(6.0),
                range: None,
                shadow_distance: None,
                size: 0.0,
            },
            RenderLight {
                kind: RenderLightKind::Point,
                position: Vec3::new(1.3, 1.3, 0.2),
                direction: Vec3::NEG_Y,
                color: Vec3::splat(6.0),
                range: None,
                shadow_distance: None,
                size: 0.0,
            },
        ],
        ..Stores::default()
    };

    // Steep alternating left/right normal map (`nx = +-0.82`, `nz = sqrt(1 - 0.82^2) ~ 0.57`).
    let map_w = 16u32;
    let map_h = 16u32;
    let mut normal_pixels = Vec::with_capacity((map_w * map_h * 4) as usize);
    for _y in 0..map_h {
        for x in 0..map_w {
            let nx: f32 = if (x / 2).is_multiple_of(2) {
                -0.82
            } else {
                0.82
            };
            let nz = (1.0 - nx * nx).sqrt();
            let enc = |v: f32| ((v * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            normal_pixels.extend_from_slice(&[enc(nx), enc(0.0), enc(nz), 255]);
        }
    }
    let normal_tex = stores
        .textures
        .add(
            "steep stripes normal",
            [map_w, map_h],
            &normal_pixels,
            Texels::Map(Map::Normal),
        )
        .expect("normal map");

    let matte = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        workflow: metallic(0.0, 0.95),
        specular: 0.0,
        ..Material::default()
    };
    let bumped = Material {
        normal_texture: Some(Sampled {
            texture: normal_tex,
            nearest: true,
            wrap: Wrap::Repeat,
        }),
        normal_scale: 1.0,
        ..matte
    };

    let square = model_square(&mut stores.meshes);
    let matte_id = stores.materials.add(&matte);
    let bumped_id = stores.materials.add(&bumped);
    let part_bumped = stores.materials.add(&part_material(0));
    let part_flat = stores.materials.add(&part_material(1));
    let (mats, shaders) = (&stores.materials, &mut stores.shaders);
    let matte_draw = MeshDraw::with_material(square, matte_id, mats, shaders);
    let bumped_draw = MeshDraw::with_material(square, bumped_id, mats, shaders);
    let part_bumped_draw = MeshDraw::with_material(square, part_bumped, mats, shaders);
    let part_flat_draw = MeshDraw::with_material(square, part_flat, mats, shaders);

    let mut draws = Draws::default();
    let mut parts = Draws::default();

    // Symmetric room: floor, ceiling, left wall, right wall, and a split back wall:
    // top half = steep normal-mapped wall, bottom half = flat control wall.
    draws.push_draw(facing_up(4.0, Vec3::new(0.0, 0.0, 0.0)), &matte_draw, 0);
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 4.0, 1.0),
            Quat::from_rotation_x(FRAC_PI_2),
            Vec3::new(0.0, 2.6, 0.0),
        ),
        &matte_draw,
        0,
    );
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 2.6, 1.0),
            Quat::from_rotation_y(FRAC_PI_2),
            Vec3::new(-2.0, 1.3, 0.0),
        ),
        &matte_draw,
        0,
    );
    draws.push_draw(
        Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 2.6, 1.0),
            Quat::from_rotation_y(-FRAC_PI_2),
            Vec3::new(2.0, 1.3, 0.0),
        ),
        &matte_draw,
        0,
    );
    let upper_back = Mat4::from_scale_rotation_translation(
        Vec3::new(3.6, 1.1, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.0, 1.85, -1.8),
    );
    let lower_back = Mat4::from_scale_rotation_translation(
        Vec3::new(3.6, 1.1, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.0, 0.75, -1.8),
    );
    draws.push_draw(upper_back, &bumped_draw, 1);
    draws.push_draw(lower_back, &matte_draw, 2);
    parts.push_draw(upper_back, &part_bumped_draw, 1);
    parts.push_draw(lower_back, &part_flat_draw, 2);

    let viewport = filling([SIZE, SIZE]);
    let viewpoint = look_at(
        Vec3::new(0.0, 1.3, 1.4),
        Vec3::new(0.0, 1.3, -1.8),
        60.0,
        0.05,
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);

    let light = BounceLight { spacing: 0.5 };
    let (settle_frames, bounce) = settle_bounce(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        MAX_SETTLE_FRAMES,
    );
    assert_all_finite(&bounce, "normal mapped bounce");

    let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));
    let (bumped_mean, bumped_px) = mean_over(&bounce, &inside, &[0]);
    let (flat_mean, flat_px) = mean_over(&bounce, &inside, &[1]);
    let bumped_lums: Vec<f32> = bounce
        .iter()
        .zip(&inside)
        .filter(|(_, p)| **p == 0)
        .map(|(c, _)| luminance(*c))
        .collect();
    let min_bumped = bumped_lums.iter().copied().fold(f32::INFINITY, f32::min);
    let max_bumped = bumped_lums.iter().copied().fold(0.0f32, f32::max);
    let bumped_lum = luminance(bumped_mean);
    let flat_lum = luminance(flat_mean);
    println!(
        "normal_mapped_wall: settled in {settle_frames}f; bumped_lum={bumped_lum:.4} \
         (min={min_bumped:.4}, max={max_bumped:.4}, {bumped_px} px), flat_lum={flat_lum:.4} \
         ({flat_px} px)"
    );
    assert!(bumped_px >= 500 && flat_px >= 500);
    assert!(
        bumped_lum > flat_lum * 0.65,
        "steep normal-mapped wall lost too much bounce light compared to flat control: \
         bumped={bumped_lum:.4} vs flat={flat_lum:.4}"
    );
    assert!(
        min_bumped > bumped_lum * 0.55,
        "dark normal-bias stripes detected on steep normal-mapped wall: min={min_bumped:.4} vs \
         mean={bumped_lum:.4}"
    );

    shut_down(renderer);
}

/// Walls that glow by a texture of fine bright spots light a floor evenly, as a glow of its mean
/// would: a probe's ray finds what the patch it stands for gives off, not what one texel does.
///
/// So do walls that take it from the middle of a black atlas, as a lamp's panel does: none of the
/// black round it dims them.
pub(crate) fn bounce_light_of_a_finely_textured_glow_is_even() {
    const SIZE: [u32; 2] = [64, 48];
    const TEXELS: u32 = 256;
    // Down at the floor alone.
    let viewpoint = look_at(
        Vec3::new(0.0, 1.6, 0.6),
        Vec3::new(0.0, 0.0, -0.1),
        45.0,
        0.05,
    );
    let viewport = filling(SIZE);
    for (what, margin) in [("whole", 0), ("in an atlas", 64)] {
        let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
            return;
        };
        let mut stores = Stores::default();
        // One texel in 16 is white, and glows by 16.
        let lit = margin..TEXELS - margin;
        let texels: Vec<u8> = (0..TEXELS * TEXELS)
            .flat_map(|i| {
                let [x, y] = [i % TEXELS, i / TEXELS];
                let spot = x.is_multiple_of(4) && y.is_multiple_of(4);
                let level = if spot && lit.contains(&x) && lit.contains(&y) {
                    255
                } else {
                    0
                };
                [level, level, level, 255]
            })
            .collect();
        let spots = Texels::Color(Mipmaps::Averaged);
        let spots = (stores.textures).add("spots", [TEXELS; 2], &texels, spots);
        let spots = Sampled {
            texture: spots.expect("spots"),
            nearest: false,
            wrap: Wrap::Repeat,
        };
        let gray = Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        };
        let glowing = Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            emissive: Vec3::splat(16.0),
            emissive_texture: spots,
            ..gray
        };
        let [from, to] = [lit.start, lit.end].map(|at| at as f32 / TEXELS as f32);
        let uvs = [[from, to], [to, to], [to, from], [from, from]].map(Vec2::from_array);
        let mut draws = Draws::default();
        // A room of 3 by 2 by 3, 0.2 thick.
        for (name, [low, high], material) in [
            ("floor", [[-1.7, -0.2, -1.7], [1.7, 0.0, 1.7]], &gray),
            ("ceiling", [[-1.7, 2.0, -1.7], [1.7, 2.2, 1.7]], &glowing),
            ("left wall", [[-1.7, 0.0, -1.7], [-1.5, 2.0, 1.7]], &glowing),
            ("right wall", [[1.5, 0.0, -1.7], [1.7, 2.0, 1.7]], &glowing),
            ("back wall", [[-1.5, 0.0, -1.7], [1.5, 2.0, -1.5]], &glowing),
            ("front wall", [[-1.5, 0.0, 1.5], [1.5, 2.0, 1.7]], &glowing),
        ] {
            let quads = box_quads(Vec3::from_array(low), Vec3::from_array(high));
            let vertices = flat(quads.iter().map(|quad| (quad, &uvs)));
            draw_triangles(&mut stores, &mut draws, name, &vertices, material);
        }
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let light = render_bounce_frames(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            BounceLight { spacing: 0.5 },
            Some(ViewMode::Shading(Channel::BounceLight)),
            1.0,
            24,
        );
        shut_down(renderer);
        // The floor sees a glow of 1 wherever it looks, and is half white.
        let mean = mean_luminance(&light);
        let off = light.iter().map(|&at| luminance(at) / mean - 1.0);
        let uneven = (off.map(|off| off * off).sum::<f32>() / light.len() as f32).sqrt();
        println!("glow {what}: the floor shows {mean:.4} of 0.5, {uneven:.4} uneven");
        assert!(
            (mean / 0.5 - 1.0).abs() < 0.05 && uneven < 0.04,
            "glow {what}: a floor under a glow of 1 shows {mean:.4} of 0.5, {uneven:.4} uneven"
        );
    }
}

/// A mirror shows a metal floor's reflection of a wall, not of the sky above the floor.
///
/// The floor, the open sky over it and a dark wall at its end are behind the camera, so only rays
/// find them. Paths find the wall's 0.05 of the sky's light in it. By the sky that the floor's normal
/// sees, it would show 0.50, by what the probes see over a hemisphere about its mirror way 0.29, and by
/// the sky's share round that way 0.12.
pub(crate) fn metal_in_a_mirror_reflects_what_stands_before_it() {
    const SIZE: [u32; 2] = [96, 96];
    let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [16, 8], |_, y| [f32::from(y < 4); 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let metal = |color: f32, roughness: f32| Material {
        base_color: Vec4::new(color, color, color, 1.0),
        workflow: metallic(1.0, roughness),
        ..Material::default()
    };
    let dark = Material {
        base_color: Vec4::new(0.05, 0.05, 0.05, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    let mut draws = Draws::default();
    for (name, min, max, material) in [
        (
            "mirror",
            [-2.0, 0.0, -0.2],
            [2.0, 2.5, 0.0],
            metal(1.0, 0.0),
        ),
        ("floor", [-3.0, -0.2, 0.0], [3.0, 0.0, 3.0], metal(0.9, 0.3)),
        ("wall", [-3.0, -0.2, 3.0], [3.0, 4.0, 3.2], dark),
    ] {
        let corners = [Vec3::from_array(min), Vec3::from_array(max)];
        push_box(&mut stores, &mut draws, None, name, corners, &material);
    }
    let viewport = filling(SIZE);
    // Where the mirror shows the floor 1.5 to 2.8 from it.
    let shown = Vec3::new(0.0, 0.63, 0.0);
    let viewpoint = look_at(Vec3::new(0.0, 1.0, 1.2), shown, 6.0, 0.05);
    let view = (viewport, viewpoint, &draws);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for _ in 0..unless_lavapipe(60, 24) {
        let data = RenderData {
            bounce_light: Some(BounceLight { spacing: 0.5 }),
            reflections: Some(Reflections {
                ray_traced: true,
                ..Reflections::default()
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let raster = mean_luminance(&light_read(&renderer));
    let paths = unless_lavapipe(256, 64);
    let traced = mean_luminance(&traced_light(&mut renderer, &mut stores, view, paths, 8));
    println!("metal in a mirror: {raster:.3}, and paths' {traced:.3}");
    assert!(
        raster < traced + 0.12,
        "metal in a mirror shows {raster:.3} of the sky, and paths {traced:.3}"
    );
    shut_down(renderer);
}

/// Verifies specular sky occlusion crushes covered-floor sky leaks while keeping grazing mirrors bright.
pub(crate) fn bounce_light_covered_glossy_floor_and_open_mirror_specular() {
    const SIZE: [u32; 2] = [128, 96];
    let viewport = filling(SIZE);

    // Part A: Smooth (`roughness = 0.05`) glossy metallic floor under an opaque roof + 3 walls.
    let covered_ratio = {
        let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
            return;
        };
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, y| {
            if y < 4 {
                [1.0, 1.0, 1.0]
            } else {
                [0.0, 0.0, 0.0]
            }
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let glossy_floor = Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        };
        let dark_shelter = Material {
            base_color: Vec4::new(0.05, 0.05, 0.05, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        };
        let mut draws = Draws::default();
        let mut parts = Draws::default();
        // Glossy floor inside shelter.
        push_box(
            &mut stores,
            &mut draws,
            Some((&mut parts, 0)),
            "covered glossy floor",
            [Vec3::new(-3.0, -0.2, -3.0), Vec3::new(3.0, 0.0, 3.0)],
            &glossy_floor,
        );
        // Deep opaque roof + back/left/right walls blocking the upper sky hemisphere.
        push_box(
            &mut stores,
            &mut draws,
            None,
            "roof",
            [Vec3::new(-3.2, 2.0, -3.2), Vec3::new(3.2, 2.3, 3.2)],
            &dark_shelter,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "back wall",
            [Vec3::new(-3.2, 0.0, -3.2), Vec3::new(3.2, 2.0, -2.9)],
            &dark_shelter,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "left wall",
            [Vec3::new(-3.2, 0.0, -3.2), Vec3::new(-2.9, 2.0, 3.2)],
            &dark_shelter,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "right wall",
            [Vec3::new(2.9, 0.0, -3.2), Vec3::new(3.2, 2.0, 3.2)],
            &dark_shelter,
        );

        let viewpoint = look_at(
            Vec3::new(0.0, 1.2, 2.4),
            Vec3::new(0.0, 0.0, -1.2),
            55.0,
            0.05,
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);
        let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));

        // Unoccluded baseline (`bounce_light: None`).
        renderer.read_light(true);
        render_without_ui(
            &mut renderer,
            RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                bounce_light: None,
                ..stores.data(viewport, viewpoint, &draws)
            },
        );
        let unbounced = light_read(&renderer);
        let (unbounced_floor, floor_px) = mean_over(&unbounced, &inside, &[0]);

        let light = BounceLight { spacing: 0.5 };
        let (frames, bounced) = settle_bounce(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            light,
            None,
            MAX_SETTLE_FRAMES,
        );
        assert_all_finite(&bounced, "covered glossy floor");
        let (bounced_floor, _) = mean_over(&bounced, &inside, &[0]);
        let ratio = luminance(bounced_floor) / luminance(unbounced_floor).max(1e-6);
        println!(
            "covered_glossy_floor: settled in {frames}f; bounced={:.4} vs unbounced={:.4}, \
             ratio={ratio:.3} ({floor_px} px)",
            luminance(bounced_floor),
            luminance(unbounced_floor)
        );
        assert!(floor_px >= 400, "covered floor visible: {floor_px}");
        assert!(
            luminance(unbounced_floor) > 0.7,
            "unoccluded glossy baseline should reflect bright sky: {unbounced_floor}"
        );
        shut_down(renderer);
        ratio
    };
    assert!(
        covered_ratio < 0.25,
        "covered glossy floor sky reflection was not strongly occluded: ratio={covered_ratio:.3}"
    );

    // Part B: Open-sky grazing mirror (`roughness = 0.05`, no roof) must stay bright and un-grayed.
    let open_ratio = {
        let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
            return;
        };
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, y| {
            if y < 4 {
                [1.0, 1.0, 1.0]
            } else {
                [0.0, 0.0, 0.0]
            }
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let mirror = Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.05),
            ..Material::default()
        };
        let mut draws = Draws::default();
        let mut parts = Draws::default();
        push_box(
            &mut stores,
            &mut draws,
            Some((&mut parts, 0)),
            "open mirror",
            [Vec3::new(-12.0, -0.2, -12.0), Vec3::new(12.0, 0.0, 12.0)],
            &mirror,
        );
        // Grazing viewpoint (~10 degrees above the plane).
        let viewpoint = look_at(
            Vec3::new(0.0, 0.9, 5.0),
            Vec3::new(0.0, 0.0, 0.0),
            45.0,
            0.05,
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);
        let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));

        renderer.read_light(true);
        render_without_ui(
            &mut renderer,
            RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                bounce_light: None,
                ..stores.data(viewport, viewpoint, &draws)
            },
        );
        let unbounced = light_read(&renderer);
        let (unbounced_mirror, mirror_px) = mean_over(&unbounced, &inside, &[0]);

        let light = BounceLight { spacing: 0.5 };
        let (frames, bounced) = settle_bounce(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            light,
            None,
            MAX_SETTLE_FRAMES,
        );
        assert_all_finite(&bounced, "open grazing mirror");
        let (bounced_mirror, _) = mean_over(&bounced, &inside, &[0]);
        let ratio = luminance(bounced_mirror) / luminance(unbounced_mirror).max(1e-6);
        println!(
            "open_grazing_mirror: settled in {frames}f; bounced={:.4} vs unbounced={:.4}, \
             ratio={ratio:.3} ({mirror_px} px)",
            luminance(bounced_mirror),
            luminance(unbounced_mirror)
        );
        assert!(mirror_px >= 400, "open mirror visible: {mirror_px}");
        shut_down(renderer);
        ratio
    };
    assert!(
        open_ratio >= 0.90,
        "open-sky grazing mirror was grayed out by specular sky occlusion: ratio={open_ratio:.3}"
    );
}

/// Verifies a rough metallic block in a sky-less room receives colored specular bounce light.
pub(crate) fn bounce_light_skyless_rough_metal_receives_specular_bounce() {
    const SIZE: [u32; 2] = [128, 96];
    let Some(mut renderer) = bounce_renderer(SIZE[0], SIZE[1]) else {
        return;
    };
    let mut stores = Stores {
        lights: vec![RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::new(-1.1, 1.3, -0.4),
            direction: Vec3::NEG_Y,
            color: Vec3::splat(14.0),
            range: None,
            shadow_distance: None,
            size: 0.0,
        }],
        ..Stores::default()
    };
    // Sky-less (`specular_levels == 0`).
    assert!(stores.sky.is_none() && stores.atmosphere.is_none());

    let charcoal = Material {
        base_color: Vec4::new(0.12, 0.12, 0.12, 1.0),
        workflow: metallic(0.0, 0.95),
        specular: 0.0,
        ..Material::default()
    };
    let vivid_red = Material {
        base_color: Vec4::new(0.95, 0.04, 0.03, 1.0),
        workflow: metallic(0.0, 0.95),
        specular: 0.0,
        ..Material::default()
    };
    let rough_metal = Material {
        base_color: Vec4::new(0.95, 0.95, 0.95, 1.0),
        workflow: metallic(1.0, 0.35),
        ..Material::default()
    };

    let mut draws = Draws::default();
    let mut parts = Draws::default();
    // Room enclosure (dark charcoal floor/ceiling so the vivid red walls dominate indirect bounce).
    push_box(
        &mut stores,
        &mut draws,
        None,
        "floor",
        [Vec3::new(-2.2, -0.2, -2.2), Vec3::new(2.2, 0.0, 2.2)],
        &charcoal,
    );
    push_box(
        &mut stores,
        &mut draws,
        None,
        "ceiling",
        [Vec3::new(-2.2, 2.4, -2.2), Vec3::new(2.2, 2.6, 2.2)],
        &charcoal,
    );
    push_box(
        &mut stores,
        &mut draws,
        None,
        "red left wall",
        [Vec3::new(-2.4, 0.0, -2.2), Vec3::new(-2.0, 2.4, 2.2)],
        &vivid_red,
    );
    push_box(
        &mut stores,
        &mut draws,
        None,
        "red back wall",
        [Vec3::new(-2.2, 0.0, -2.4), Vec3::new(2.2, 2.4, -2.0)],
        &vivid_red,
    );
    // Rough metallic block (`metallic = 1.0, roughness = 0.35`, zero diffuse reflectance).
    push_box(
        &mut stores,
        &mut draws,
        Some((&mut parts, 4)),
        "rough metal block",
        [Vec3::new(-0.35, 0.0, -0.55), Vec3::new(0.55, 1.1, 0.35)],
        &rough_metal,
    );

    let viewport = filling(SIZE);
    let viewpoint = look_at(
        Vec3::new(1.35, 1.25, 1.55),
        Vec3::new(0.05, 0.55, -0.1),
        55.0,
        0.05,
    );
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);

    let light = BounceLight { spacing: 0.4 };
    let view = (viewport, viewpoint, &draws);
    let (settle_frames, bounce) = nearly_settle_bounce(
        &mut renderer,
        &mut stores,
        view,
        light,
        Some(ViewMode::Shading(Channel::BounceLight)),
        1.0,
        24,
    );
    assert_all_finite(&bounce, "skyless rough metal bounce");

    let spec_channel = render_bounce_frames(
        &mut renderer,
        &mut stores,
        view,
        light,
        Some(ViewMode::Shading(Channel::SpecularLight)),
        1.0,
        1,
    );
    assert_all_finite(&spec_channel, "skyless rough metal specular");

    // Control without bounce light (`Channel::BounceLight` is 0).
    renderer.read_light(true);
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            bounce_light: None,
            view_mode: Some(ViewMode::Shading(Channel::BounceLight)),
            ..stores.data(viewport, viewpoint, &draws)
        },
    );
    let no_bounce = light_read(&renderer);

    let inside = parts_inside(&mut renderer, &mut stores, (viewport, viewpoint, &parts));
    let (metal_bounce, metal_px) = mean_over(&bounce, &inside, &[4]);
    let (metal_spec, _) = mean_over(&spec_channel, &inside, &[4]);
    let (metal_none, _) = mean_over(&no_bounce, &inside, &[4]);
    println!(
        "skyless_rough_metal: {settle_frames} frames; bounce={metal_bounce}, \
         spec={metal_spec}, no_bounce={metal_none} ({metal_px} px)"
    );
    assert!(metal_px >= 200, "rough metal block visible: {metal_px}");
    assert!(
        luminance(metal_none) < 1e-4,
        "bounce channel without bounce light should be zero: {metal_none}"
    );
    assert!(
        luminance(metal_bounce) > 0.05,
        "rough metallic block in sky-less room received no specular bounce: {metal_bounce}"
    );
    assert!(
        metal_bounce.x > metal_bounce.y * 2.0 && metal_bounce.x > metal_bounce.z * 2.0,
        "specular bounce on white metal should pick up vivid red wall color: {metal_bounce}"
    );
    assert!(
        luminance(metal_spec) >= luminance(metal_bounce) * 0.9,
        "metallic bounce must flow into specular light: spec={metal_spec} vs bounce={metal_bounce}"
    );

    shut_down(renderer);
}

/// Verifies walked-BVH bounce lighting matches hardware ray queries on a multi-material scene.
///
/// Runs the walked leg on every GPU and compares against `Tracing::Queried` whenever the device
/// supports ray queries (marking the queried comparison skipped otherwise, matching
/// `walked_paths_find_what_ray_queries_find`).
pub(crate) fn walked_bounce_light_matches_queried() {
    const SIZE: u32 = 96;
    const BARS: u32 = 8;

    let render_mode = |tracing: Tracing| -> Option<(u32, Vec<Vec3>, Vec<u8>)> {
        let mut renderer = bounce_renderer_with(SIZE, SIZE, tracing, false)?;
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, y| {
            if y < 2 {
                [0.45, 0.5, 0.6]
            } else {
                [0.05, 0.05, 0.05]
            }
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            color: Vec3::splat(4.0),
            ..sun(Vec3::new(-0.4, -0.9, -0.35), None)
        }];

        let gray = Material {
            base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
            workflow: metallic(0.0, 0.85),
            ..Material::default()
        };
        let red = Material {
            base_color: Vec4::new(0.85, 0.1, 0.08, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        };
        let green = Material {
            base_color: Vec4::new(0.12, 0.75, 0.14, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        };
        let emissive_mat = Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(0.0, 1.0),
            emissive: Vec3::new(6.0, 4.5, 1.5),
            ..Material::default()
        };
        let glass = Material {
            base_color: Vec4::ONE,
            workflow: metallic(0.0, 0.0),
            transmission: 1.0,
            ior: 1.5,
            volume: Some(Volume {
                attenuation_color: Vec3::ONE,
                attenuation_distance: f32::INFINITY,
            }),
            double_sided: false,
            ..Material::default()
        };
        let blended = Material {
            base_color: Vec4::new(0.9, 0.3, 0.2, 0.5),
            alpha: AlphaMode::Blend,
            double_sided: true,
            ..Material::default()
        };
        let texels: Vec<u8> = (0..2 * BARS)
            .flat_map(|x| [0, 0, 0, if x % 2 == 0 { 255 } else { 0 }])
            .collect();
        let bars = stores
            .textures
            .add(
                "bounce bars",
                [2 * BARS, 1],
                &texels,
                Texels::Color(Mipmaps::None),
            )
            .expect("bars texture");
        let fence = Material {
            base_color_texture: Sampled {
                texture: bars,
                nearest: true,
                wrap: Wrap::Clamp,
            },
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            double_sided: true,
            ..Material::default()
        };

        let mut draws = Draws::default();
        // Floor + colored walls + overhang roof.
        push_box(
            &mut stores,
            &mut draws,
            None,
            "floor",
            [Vec3::new(-4.0, -1.2, -4.0), Vec3::new(4.0, -1.0, 4.0)],
            &gray,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "red wall",
            [Vec3::new(-3.2, -1.0, -3.5), Vec3::new(-2.9, 2.2, 1.5)],
            &red,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "green wall",
            [Vec3::new(2.9, -1.0, -3.5), Vec3::new(3.2, 2.2, 1.5)],
            &green,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "back wall",
            [Vec3::new(-3.2, -1.0, -3.5), Vec3::new(3.2, 2.2, -3.2)],
            &gray,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "emissive bar",
            [Vec3::new(-0.8, 1.6, -3.18), Vec3::new(0.8, 1.9, -3.05)],
            &emissive_mat,
        );
        push_box(
            &mut stores,
            &mut draws,
            None,
            "solid glass block",
            [Vec3::new(-0.3, -1.0, -1.4), Vec3::new(0.3, 0.2, -0.8)],
            &glass,
        );

        let square = model_square(&mut stores.meshes);
        let ball = sphere(&mut stores.meshes, 0.75, 20, 40);
        let gray_id = stores.materials.add(&gray);
        let fence_id = stores.materials.add(&fence);
        let blended_id = stores.materials.add(&blended);
        let (mats, shaders) = (&stores.materials, &mut stores.shaders);
        let ball_draw = MeshDraw::with_material(ball, gray_id, mats, shaders);
        let fence_draw = MeshDraw::with_material(square, fence_id, mats, shaders);
        let blended_draw = MeshDraw::with_material(square, blended_id, mats, shaders);

        draws.push_draw(
            Mat4::from_translation(Vec3::new(-1.5, -0.25, -1.0)),
            &ball_draw,
            6,
        );
        // Mirrored sphere (negative scale flips triangle winding in world space).
        draws.push_draw(
            Mat4::from_translation(Vec3::new(1.5, -0.2, -1.2))
                * Mat4::from_scale(Vec3::new(-1.0, 1.1, 0.9)),
            &ball_draw,
            7,
        );
        draws.push_draw(
            Mat4::from_translation(Vec3::new(-0.8, -0.2, 0.6))
                * Mat4::from_rotation_y(0.4)
                * Mat4::from_scale(Vec3::splat(1.6)),
            &fence_draw,
            8,
        );
        draws.push_draw(
            Mat4::from_translation(Vec3::new(1.1, -0.1, 0.5))
                * Mat4::from_rotation_y(-0.3)
                * Mat4::from_scale(Vec3::splat(1.4)),
            &blended_draw,
            9,
        );

        let viewport = filling([SIZE, SIZE]);
        let viewpoint = look_at(
            Vec3::new(0.0, 1.5, 4.2),
            Vec3::new(0.0, 0.0, -1.2),
            55.0,
            0.1,
        );
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let light = BounceLight { spacing: 0.5 };
        let (frames, bounce) = nearly_settle_bounce(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            light,
            Some(ViewMode::Shading(Channel::BounceLight)),
            1.0,
            24,
        );
        assert_all_finite(&bounce, "walked vs queried bounce");
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        Some((frames, bounce, pixels))
    };

    let (walked_frames, walked_light, walked_pixels) =
        render_mode(Tracing::Walked).expect("any GPU walks hierarchies");
    let walked_mean = walked_light.iter().copied().sum::<Vec3>() / walked_light.len() as f32;
    println!("walked_bounce_light: {walked_frames} frames, mean_bounce={walked_mean}");
    assert!(
        luminance(walked_mean) > 0.05,
        "walked multi-material bounce light should be bright and non-zero: {walked_mean}"
    );

    let Some((queried_frames, queried_light, queried_pixels)) = render_mode(Tracing::Queried)
    else {
        return;
    };
    let queried_mean = queried_light.iter().copied().sum::<Vec3>() / queried_light.len() as f32;
    let energy_off = (luminance(walked_mean) / luminance(queried_mean).max(1e-6) - 1.0).abs();
    let dist = linear_distance(&walked_pixels, &queried_pixels);
    let (mean_d, p99_d, max_d) = srgb_delta_stats(&walked_light, &queried_light);
    println!(
        "walked_vs_queried: walked={walked_frames}f ({walked_mean}), \
         queried={queried_frames}f ({queried_mean}), energy_off={:.2}%, \
         linear_dist={dist:.4}, srgb_delta mean={mean_d:.2} p99={p99_d:.2} max={max_d:.2}",
        100.0 * energy_off
    );
    // Walked updates 512 probes a frame and queried 1,024, by different ray rotations. So dark-pixel
    // sRGB p99 carries ~10 levels of independent Monte Carlo variance even when linear distance
    // (~0.003) and mean energy (~0.06%) match.
    assert!(
        energy_off < 0.10 && dist < 0.03 && p99_d <= 12.0,
        "walked bounce light diverged from queried: energy_off={:.2}%, linear_dist={dist:.4}, \
         p99={p99_d:.2}",
        100.0 * energy_off
    );
}
