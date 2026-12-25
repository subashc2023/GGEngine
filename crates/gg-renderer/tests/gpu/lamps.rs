//! Shadows of point and spot lights.

use std::f32::consts::{FRAC_PI_2, PI};

use gg_core::math::{DVec3, Mat3, Mat4, Quat, Vec3, Vec4};
use gg_renderer::{
    AlphaMode, Draws, Fog, LampShadows, Material, MaterialId, MeshDraw, Mipmaps, Projection,
    RenderData, RenderLight, RenderLightKind, Renderer, Sampled, ShadowQuality, ViewMode,
    Viewpoint, Viewport,
};

use crate::support::*;

/// The most frames lamps take to draw their tiles and fade them in, in these tests' scenes.
const SETTLED: usize = 64;

fn point(position: Vec3, candela: f32, size: f32) -> RenderLight {
    RenderLight {
        kind: RenderLightKind::Point,
        position,
        direction: Vec3::NEG_Z,
        color: Vec3::splat(candela),
        range: Some(30.0),
        shadow_distance: Some(100.0),
        size,
    }
}

fn from(position: Vec3, toward: Vec3, fov: f32) -> Viewpoint {
    let up = if toward.y.abs() > 0.9 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let back = -toward.normalize();
    let right = up.cross(back).normalize();
    let turned = Mat3::from_cols(right, back.cross(right), back);
    Viewpoint {
        position: position.as_dvec3(),
        rotation: Quat::from_mat3(&turned),
        projection: Projection::Perspective { fov, near: 0.05 },
    }
}

fn matte(stores: &mut Stores, color: Vec3) -> MaterialId {
    stores.materials.add(&Material {
        base_color: color.extend(1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    })
}

/// Renders until the lamps' tiles are drawn, and answers what the last frame did.
fn settle_lamps(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewpoint: Viewpoint,
    draws: &Draws,
    size: u32,
) -> LampShadows {
    let viewport = filling([size; 2]);
    settle(renderer, stores, viewport, viewpoint, draws);
    for _ in 0..SETTLED {
        render_without_ui(renderer, stores.data(viewport, viewpoint, draws));
        let lamps = renderer.lamp_shadows();
        if !lamps.settling && lamps.drawn == 0 {
            return lamps;
        }
    }
    panic!(
        "lamps unsettled after {SETTLED} frames: {:?}",
        renderer.lamp_shadows()
    );
}

/// The pixels a side of the frames held to paths'.
const SIZE: u32 = 200;

/// Whether pixel `at` of `viewpoint`'s view of [`room`] shows a wall within 15 cm of another.
fn in_corner(viewpoint: Viewpoint, size: u32, at: [i32; 2]) -> bool {
    let across = at.map(|at| (at as f32 + 0.5) / size as f32 * 2.0 - 1.0);
    // A quarter turn's view reaches a unit off its axis a unit ahead.
    let way = viewpoint.rotation * Vec3::new(across[0], -across[1], -1.0);
    let from = viewpoint.position.as_vec3();
    let reach = (way.signum() * 5.0 - from) / way;
    let hit = (from + way * reach.min_element()).abs();
    hit.to_array()
        .into_iter()
        .filter(|&side| side > 4.85)
        .count()
        > 1
}

/// Checks `raster` against `traced`, frames of `viewpoint`'s view of [`room`], off shadows' edges and off
/// what's red, and off walls' corners: each pixel whose neighbors within 6 are all lit, or none, in both alike.
/// Answers how many it checked in light and in shadow.
fn match_paths(what: &str, viewpoint: Viewpoint, raster: &[u8], traced: &[u8]) -> [usize; 2] {
    let (size, beside) = (SIZE, 6);
    let at = |frame: &[u8], x: i32, y: i32| pixel_at(frame, size, [x as u32, y as u32]);
    let (mut checked, mut wrong) = ([0; 2], Vec::new());
    // Past the frame's sides, an edge may be as near.
    for y in beside..size as i32 - beside {
        for x in beside..size as i32 - beside {
            let around = || {
                (-beside..=beside)
                    .flat_map(move |j| (-beside..=beside).map(move |i| [x + i, y + j]))
                    .map(|[x, y]| at(traced, x, y))
            };
            let lit = |pixel: &[u8; 4]| pixel[1] > 8;
            if around().any(|pixel| pixel[0] > pixel[1].saturating_add(12)) {
                continue;
            }
            let shadowed = !lit(&at(traced, x, y));
            if around().any(|pixel| lit(&pixel) == shadowed) {
                continue;
            }
            // Where two walls meet, paths average both in a pixel, and the filter's texels reach
            // the wall beside.
            if in_corner(viewpoint, size, [x, y]) {
                continue;
            }
            checked[usize::from(shadowed)] += 1;
            let (raster, traced) = (at(raster, x, y), at(traced, x, y));
            if raster[1].abs_diff(traced[1]) > 4 {
                wrong.push(([x, y], raster, traced));
            }
        }
    }
    if !wrong.is_empty() {
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("lamps");
        std::fs::create_dir_all(&dir).expect("a folder for the images");
        let mut marked = traced.to_vec();
        for ([x, y], ..) in &wrong {
            let pixel = (*y as usize * size as usize + *x as usize) * 4;
            marked[pixel..pixel + 3].copy_from_slice(&[255, 0, 255]);
        }
        for (name, frame) in [("raster", raster), ("traced", traced), ("wrong", &marked)] {
            write_png(&dir.join(format!("{what}_{name}.png")), size, size, frame);
        }
    }
    assert!(
        wrong.is_empty(),
        "{what}: {} of {checked:?} pixels apart, such as {:?}; see target/tmp/lamps",
        wrong.len(),
        &wrong[..wrong.len().min(4)]
    );
    checked
}

/// The frame that paths of no bounces show: the light's own, of sharp shadows.
fn traced_direct(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
) -> Vec<u8> {
    const SAMPLES: u32 = 16;
    for _ in 0..200 {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(SAMPLES),
                bounces: 0,
            }),
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        if renderer.path_traced() == Some(SAMPLES) {
            return frame_pixels(renderer);
        }
    }
    panic!("{:?} of {SAMPLES} paths a pixel", renderer.path_traced());
}

/// A room 10 units a side, balls round a light in it: one toward each wall, and others toward the
/// edges and corners between the light's faces.
fn room(stores: &mut Stores, light: Vec3) -> Draws {
    let wall = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 24, 32);
    let white = matte(stores, Vec3::splat(0.8));
    let red = matte(stores, Vec3::new(0.8, 0.01, 0.01));
    let wall = MeshDraw::with_material(wall, white, &stores.materials, &mut stores.shaders);
    let ball = MeshDraw::with_material(ball, red, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    for way in ways() {
        let turned = Quat::from_rotation_arc(Vec3::Z, -way);
        let at =
            Mat4::from_scale_rotation_translation(Vec3::new(10.0, 10.0, 1.0), turned, way * 5.0);
        draws.push_draw(at, &wall, 0);
    }
    let between = [
        Vec3::new(1.0, 1.0, 0.0),
        Vec3::new(-1.0, 0.0, 1.0),
        Vec3::new(0.0, -1.0, -1.0),
        Vec3::new(1.0, 1.0, 1.0),
        Vec3::new(-1.0, 1.0, -1.0),
        Vec3::new(1.0, -1.0, 1.0),
    ];
    for way in ways().into_iter().chain(between) {
        let at = light + way.normalize() * 1.7;
        let at = Mat4::from_scale_rotation_translation(Vec3::splat(0.5), Quat::IDENTITY, at);
        draws.push_draw(at, &ball, 0);
    }
    draws
}

fn ways() -> [Vec3; 6] {
    [
        Vec3::X,
        Vec3::NEG_X,
        Vec3::Y,
        Vec3::NEG_Y,
        Vec3::Z,
        Vec3::NEG_Z,
    ]
}

/// A point light's shadows match paths traced to it, pixel by pixel off their edges, on each of
/// its six faces and across the edges and corners between them.
pub(crate) fn a_point_lights_shadows_match_paths_on_every_face() {
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let light = Vec3::new(0.6, 0.3, -0.4);
    let mut stores = Stores::default();
    let draws = room(&mut stores, light);
    stores.lights = vec![point(light, 20.0, 0.0)];
    let viewport = filling([SIZE; 2]);
    let mut dark = 0;
    for (i, way) in ways().into_iter().enumerate() {
        let viewpoint = from(way * -4.8, way, FRAC_PI_2);
        let lamps = settle_lamps(&mut renderer, &mut stores, viewpoint, &draws, SIZE);
        assert_eq!((lamps.casting, lamps.wanted), (1, 1));
        let raster = frame_pixels(&mut renderer);
        let traced = traced_direct(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let [lit, shadowed] = match_paths(&format!("face_{i}"), viewpoint, &raster, &traced);
        assert!(lit > 10_000, "view {i} shows light: {lit} pixels");
        dark += shadowed;
    }
    assert!(dark > 500, "the views show shadows: {dark} pixels");
    shut_down(renderer);
}

/// A spot's shadow matches paths traced to it, in its cone and out of it, for a cone one tile holds
/// and a wider one, and at a slant.
pub(crate) fn a_spots_shadow_matches_paths() {
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let at = Vec3::new(0.6, 0.3, -0.4);
    let mut stores = Stores::default();
    let draws = room(&mut stores, at);
    let viewport = filling([SIZE; 2]);
    for (i, (outer, direction)) in [
        (0.7, Vec3::NEG_Y),
        (0.6, Vec3::new(0.5, -1.0, 0.3)),
        (1.4, Vec3::NEG_Y),
    ]
    .into_iter()
    .enumerate()
    {
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Spot {
                inner: outer * 0.8,
                outer,
            },
            direction: direction.normalize(),
            ..point(at, 40.0, 0.0)
        }];
        let viewpoint = from(Vec3::Y * 4.8, Vec3::NEG_Y, FRAC_PI_2);
        settle_lamps(&mut renderer, &mut stores, viewpoint, &draws, SIZE);
        let raster = frame_pixels(&mut renderer);
        let traced = traced_direct(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let [lit, shadowed] = match_paths(&format!("spot_{i}"), viewpoint, &raster, &traced);
        assert!(
            lit > 400 && shadowed > 300,
            "spot {i}: {lit} and {shadowed} pixels"
        );
    }
    shut_down(renderer);
}

/// No light comes through a wall 2 cm thick, up to its foot, and none of the light's side of the
/// floor or the wall shades itself.
pub(crate) fn a_lamp_leaks_no_light_past_a_thin_wall() {
    const SIZE: u32 = 256;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = matte(&mut stores, Vec3::splat(0.8));
    let square = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(16.0, Vec3::ZERO), &square, 0);
    // Its faces 1 cm to either side of x = 0, 6 units along Z and 3 high.
    for side in [1.0, -1.0] {
        let turned = Quat::from_rotation_y(side * FRAC_PI_2);
        let scale = Vec3::new(6.0, 3.0, 1.0);
        let at = Vec3::new(side * 0.01, 1.5, 0.0);
        draws.push_draw(
            Mat4::from_scale_rotation_translation(scale, turned, at),
            &square,
            0,
        );
    }
    stores.lights = vec![point(Vec3::new(-2.0, 1.5, 0.3), 20.0, 0.0)];
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 8.0, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Orthographic {
            height: 6.0,
            near: 1.0,
            far: 20.0,
        },
    };
    settle_lamps(&mut renderer, &mut stores, viewpoint, &draws, SIZE);
    let frame = frame_pixels(&mut renderer);
    // 43 pixels a unit. The wall is the pixels at the middle, and the light's to their left.
    for y in 60..200 {
        for x in 0..SIZE {
            let green = pixel_at(&frame, SIZE, [x, y])[1];
            if x >= SIZE / 2 + 2 {
                assert!(green <= 2, "light past the wall at {x}, {y}: {green}");
            } else if x + 3 < SIZE / 2 {
                assert!(
                    green > 40,
                    "the lit floor shades itself at {x}, {y}: {green}"
                );
            }
        }
    }
    shut_down(renderer);
}

/// A lamp inside its own bulb lights what's round it: nothing inside its sphere shades it. A bulb
/// past the sphere does, and one that reaches out of it only by what's outside.
pub(crate) fn a_lamp_shines_through_the_bulb_inside_its_sphere() {
    const SIZE: u32 = 128;
    let light = Vec3::new(0.0, 2.0, 0.0);
    // The floor's light under the lamp and to its side, by the lamp's size and what's round it.
    let lit = |size: f32, ball: Option<f32>, plate: Option<f32>| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let round = sphere(&mut stores.meshes, 0.5, 24, 32);
        let white = matte(&mut stores, Vec3::splat(0.8));
        let square = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
        let round = MeshDraw::with_material(round, white, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(12.0, Vec3::ZERO), &square, 0);
        if let Some(radius) = ball {
            let scale = Vec3::splat(2.0 * radius);
            let at = Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, light);
            draws.push_draw(at, &round, 0);
        }
        // A plate half a unit across, that far under the lamp.
        if let Some(under) = plate {
            draws.push_draw(facing_up(0.5, light - Vec3::Y * under), &square, 0);
        }
        stores.lights = vec![point(light, 10.0, size)];
        // From the side, under the lamp and its bulb.
        let viewpoint = from(
            Vec3::new(0.0, 1.0, 5.0),
            Vec3::new(0.0, -0.2, -1.0),
            PI / 3.0,
        );
        settle_lamps(&mut renderer, &mut stores, viewpoint, &draws, SIZE);
        let frame = frame_pixels(&mut renderer);
        let at = |x: f32| {
            let pixel = pixel_of(viewpoint, [SIZE; 2], Vec3::new(x, 0.0, 0.0));
            linear_mean(&frame, SIZE, pixel, 2).y
        };
        let found = [at(0.0), at(1.8)];
        shut_down(renderer);
        found
    };
    let bare = lit(0.0, None, None);
    let near = |a: [f32; 2], b: [f32; 2]| (0..2).all(|i| (a[i] - b[i]).abs() < 0.02 * b[i]);
    let inside = lit(0.12, Some(0.1), None);
    assert!(
        near(inside, bare),
        "a bulb in the sphere shades: {inside:?} of {bare:?}"
    );
    let past = lit(0.05, Some(0.1), None);
    assert!(
        past.iter().all(|&light| light < 1.0e-3),
        "a bulb past the sphere: {past:?}"
    );
    // The plate, 5 cm under the lamp, is in its sphere of 12 cm to 11 cm from its middle, and
    // shades past that: 65 degrees from straight down, where the floor is 4.4 units off.
    let partly = lit(0.12, None, Some(0.05));
    assert!(
        near(partly, bare),
        "a plate cut by the sphere: {partly:?} of {bare:?}"
    );
    let whole = lit(0.0, None, Some(0.05));
    assert!(
        whole.iter().all(|&light| light < 1.0e-3),
        "a plate under it: {whole:?}"
    );
}

/// A scene's balls over a floor under lamps, whose tiles are kept.
struct Lit {
    stores: Stores,
    ball: MeshDraw,
    size: u32,
}

impl Lit {
    fn new(lamps: &[RenderLight], balls: u32) -> Self {
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let round = sphere(&mut stores.meshes, 0.5, 16, 24);
        let white = matte(&mut stores, Vec3::splat(0.8));
        let square = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
        let ball = MeshDraw::with_material(round, white, &stores.materials, &mut stores.shaders);
        stores.scene.set(0, facing_up(40.0, Vec3::ZERO), &square, 1);
        stores.lights = lamps.to_vec();
        let mut lit = Self {
            stores,
            ball,
            size: 128,
        };
        for i in 0..balls {
            lit.place(1 + i, Vec3::new(i as f32 * 1.5 - 3.0, 0.8, 0.4));
        }
        lit
    }

    fn place(&mut self, slot: u32, at: Vec3) {
        let at = Mat4::from_scale_rotation_translation(Vec3::splat(0.6), Quat::IDENTITY, at);
        self.stores
            .scene
            .set(slot, at, &self.ball, 1 + u64::from(slot));
    }

    fn view(step: f32) -> Viewpoint {
        let at = Vec3::new(step * 0.05, 4.0, 7.0);
        from(at, Vec3::new(0.02 * step, -0.6, -1.0), PI / 3.0)
    }

    fn frame(&mut self, renderer: &mut Renderer, step: f32) -> LampShadows {
        let draws = Draws::default();
        let data = self
            .stores
            .data(filling([self.size; 2]), Self::view(step), &draws);
        render_without_ui(renderer, data);
        renderer.lamp_shadows()
    }

    fn settle(&mut self, renderer: &mut Renderer, step: f32) {
        let draws = Draws::default();
        settle_lamps(
            renderer,
            &mut self.stores,
            Self::view(step),
            &draws,
            self.size,
        );
        // What was set moves until it has held still.
        for _ in 0..40 {
            self.frame(renderer, step);
        }
    }
}

/// A frame of a scene that holds still draws none of its lamps' tiles, however the view moves. A
/// ball that moves is drawn over them, without what holds still once it has left, and shades as in
/// a renderer that kept nothing.
pub(crate) fn lamps_keep_their_shadows_until_a_caster_moves() {
    let lamps = [
        point(Vec3::new(-1.0, 3.0, 1.0), 15.0, 0.0),
        point(Vec3::new(2.5, 2.5, -1.0), 15.0, 0.05),
    ];
    let mut world = Lit::new(&lamps, 4);
    let mut kept = renderer(world.size, world.size);
    world.settle(&mut kept, 0.0);
    for step in 0..12 {
        let lamps = world.frame(&mut kept, step as f32);
        assert_eq!(
            (lamps.casting, lamps.drawn, lamps.moving),
            (2, 0, 0),
            "at step {step}"
        );
    }
    // It leaves the tiles of what holds still once, and is drawn over them from then on.
    let mut left = 0;
    for step in 1..8 {
        world.place(2, Vec3::new(-1.5, 0.8 + 0.1 * step as f32, 0.4));
        let lamps = world.frame(&mut kept, 11.0);
        left += lamps.drawn;
        assert!(
            lamps.moving > 0,
            "the ball is drawn at step {step}: {lamps:?}"
        );
        assert!(
            step == 1 || lamps.drawn == 0,
            "what holds still at step {step}: {lamps:?}"
        );
    }
    assert!(left > 0, "the tiles the ball left were drawn without it");
    let moved = frame_pixels(&mut kept);
    let mut fresh_world = Lit::new(&lamps, 4);
    fresh_world.place(2, Vec3::new(-1.5, 1.5, 0.4));
    let mut fresh = renderer(world.size, world.size);
    fresh_world.settle(&mut fresh, 11.0);
    let expected = frame_pixels(&mut fresh);
    assert!(
        apart(&moved, &expected) <= 2,
        "kept and fresh: {}",
        apart(&moved, &expected)
    );
    // It holds still: the tiles take it in once, then none is drawn.
    let mut drawn = 0;
    for _ in 0..40 {
        drawn += world.frame(&mut kept, 11.0).drawn;
    }
    assert!(drawn > 0, "the ball's tiles took it in");
    let after = world.frame(&mut kept, 11.0);
    assert_eq!((after.drawn, after.moving), (0, 0));
    assert!(apart(&frame_pixels(&mut kept), &expected) <= 2);
    // A lamp that moves draws all its tiles, and shades from where it is.
    world.stores.lights[0].position.x += 0.5;
    let lamps = world.frame(&mut kept, 11.0);
    assert!(lamps.drawn >= 6, "a lamp that moved: {lamps:?}");
    shut_down(kept);
    shut_down(fresh);
}

/// Lamps past the atlas's room shade without shadows, the ones that light the view least. The rest
/// keep theirs: a still view draws nothing.
pub(crate) fn lamps_past_the_atlass_room_cast_no_shadows() {
    let lamps: Vec<_> = (0..192)
        .map(|i| {
            let at = Vec3::new((i % 16) as f32 * 0.5 - 3.75, 1.5, 2.0 - (i / 16) as f32);
            point(at, if i < 16 { 8.0 } else { 0.5 }, 0.0)
        })
        .collect();
    let mut world = Lit::new(&lamps, 4);
    let mut renderer = renderer(world.size, world.size);
    let draws = Draws::default();
    let viewport = filling([world.size; 2]);
    let mut frame = |renderer: &mut Renderer| {
        let data = RenderData {
            shadow_quality: ShadowQuality::Low,
            ..world.stores.data(viewport, Lit::view(0.0), &draws)
        };
        render_without_ui(renderer, data);
        renderer.lamp_shadows()
    };
    for _ in 0..80 {
        frame(&mut renderer);
    }
    // 2,048 texels hold 1,024 tiles of 64, 960 with room to spare: 160 lamps'.
    let lamps = frame(&mut renderer);
    assert_eq!(
        lamps,
        LampShadows {
            casting: 160,
            wanted: 192,
            drawn: 0,
            moving: 0,
            settling: false
        }
    );
    shut_down(renderer);
}

/// A plate cut out by its texture casts what the texture leaves of it. Pixels written there draw
/// the tiles it's over anew, as does an image that streams there, and nothing else does: not another
/// texture's pixels, one that streams, nor a material that cuts nothing.
pub(crate) fn a_lamps_tiles_follow_the_pixels_that_cut_a_caster() {
    const SIZE: u32 = 128;
    // As the scene's own instance, and among the frame's draws.
    for kept in [true, false] {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let sides = |left: u8| {
            let texel = |i: u8| [255, 255, 255, if i < 4 { left } else { 255 - left }];
            (0..8).flat_map(texel).collect::<Vec<u8>>()
        };
        let [cut, other] = ["cut", "other"].map(|name| {
            (stores.textures.add_written(name, [8, 1], &sides(255))).expect("a texture")
        });
        // The plate's material is among others, as shaders find it by another number.
        let white = matte(&mut stores, Vec3::splat(0.8));
        let holes = |texture| Material {
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            base_color_texture: Sampled {
                texture,
                nearest: true,
                ..Sampled::of(texture)
            },
            ..Material::default()
        };
        let holed = stores.materials.add(&holes(cut));
        matte(&mut stores, Vec3::X);
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, white, materials, shaders);
        let plate = MeshDraw::with_material(square, holed, materials, shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(12.0, Vec3::ZERO), &floor, 0);
        let at = facing_up(1.6, Vec3::Y * 1.25);
        if kept {
            stores.scene.set(0, at, &plate, 1);
        } else {
            draws.push_draw(at, &plate, 1);
        }
        stores.lights = vec![point(Vec3::Y * 2.5, 10.0, 0.0)];
        let viewpoint = from(Vec3::Y * 8.0, Vec3::NEG_Y, 0.6);
        let viewport = filling([SIZE; 2]);
        settle_lamps(&mut renderer, &mut stores, viewpoint, &draws, SIZE);
        // The scene's plate moves until it has held still.
        for _ in 0..40 {
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        }
        // The floor beside the plate, in its shadow: to the left, then to the right.
        let light = |renderer: &mut Renderer| {
            let frame = frame_pixels(renderer);
            [-1.2, 1.2].map(|x| {
                let pixel = pixel_of(viewpoint, [SIZE; 2], Vec3::new(x, 0.0, 0.0));
                linear_mean(&frame, SIZE, pixel, 1).y
            })
        };
        let [left, right] = light(&mut renderer);
        assert!(left < 0.01 && right > 0.1, "kept {kept}: {left}, {right}");
        let frame = |renderer: &mut Renderer, stores: &mut Stores| {
            render_without_ui(renderer, stores.data(viewport, viewpoint, &draws));
            (renderer.lamp_shadows(), light(renderer))
        };
        stores.textures.write(other, [0, 0], [8, 1], &sides(0));
        let (lamps, _) = frame(&mut renderer, &mut stores);
        assert_eq!((lamps.casting, lamps.drawn), (1, 0), "another's pixels");
        let gray = Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        };
        stores.materials.replace(white, &gray);
        let (lamps, _) = frame(&mut renderer, &mut stores);
        assert_eq!((lamps.casting, lamps.drawn), (1, 0), "an opaque material");
        stores.textures.write(cut, [0, 0], [8, 1], &sides(0));
        let (lamps, [left, right]) = frame(&mut renderer, &mut stores);
        // The plate is under the lamp, so it's over none of the face that looks up.
        assert!((1..6).contains(&lamps.drawn), "kept {kept}: {lamps:?}");
        assert!(right < 0.01 && left > 0.05, "kept {kept}: {left}, {right}");
        assert_eq!(frame(&mut renderer, &mut stores).0.drawn, 0, "once");
        // An image that streams changes what it cuts out in the frame it comes. What streams before it
        // changes nothing.
        let streamed = (stores.textures)
            .add("streamed", [8, 1], sides(0), Mipmaps::None)
            .expect("a texture");
        stores.materials.replace(holed, &holes(streamed));
        settle_lamps(&mut renderer, &mut stores, viewpoint, &draws, SIZE);
        renderer.set_upload_budget(SMALL_BUDGET);
        // 16 frames' budget.
        (stores.textures)
            .add("large", [512, 512], vec![255; 1 << 20], Mipmaps::None)
            .expect("a texture");
        (stores.textures)
            .replace("streamed", streamed, [8, 1], sides(255), Mipmaps::None)
            .expect("a texture");
        // The frame they're queued in, and the one after, look at every caster.
        frame(&mut renderer, &mut stores);
        frame(&mut renderer, &mut stores);
        let mut still = 0;
        let (lamps, [left, right]) = (0..200)
            .find_map(|_| {
                let (lamps, light) = frame(&mut renderer, &mut stores);
                still += u32::from(lamps.drawn == 0);
                renderer.streaming().is_empty().then_some((lamps, light))
            })
            .expect("the images come");
        assert!(still > 8, "{still} frames that streamed drew no tile");
        assert!((1..6).contains(&lamps.drawn), "kept {kept}: {lamps:?}");
        assert!(left < 0.01 && right > 0.05, "kept {kept}: {left}, {right}");
        assert_eq!(frame(&mut renderer, &mut stores).0.drawn, 0, "once");
        shut_down(renderer);
    }
}

/// Lamps that move each frame, more than a frame draws the tiles of, shade a bare floor as lamps
/// without shadows do: one that waits for its turn reads no other's tiles.
pub(crate) fn lamps_that_wait_their_turn_read_their_own_tiles() {
    let lights = |frame: u32, spots: bool| -> Vec<RenderLight> {
        let (count, apart) = if spots { (60, 1.0) } else { (20, 2.0) };
        (0..count)
            .map(|i| {
                let across = (i % 5) as f32 * 2.0 - 5.0 + frame as f32 * 0.1;
                let light = point(
                    Vec3::new(across, 1.4, 3.0 - (i / 5) as f32 * apart),
                    3.0,
                    0.0,
                );
                RenderLight {
                    range: Some(6.0),
                    direction: Vec3::NEG_Y,
                    kind: if spots {
                        RenderLightKind::Spot {
                            inner: 0.5,
                            outer: 0.7,
                        }
                    } else {
                        RenderLightKind::Point
                    },
                    ..light
                }
            })
            .collect()
    };
    for spots in [false, true] {
        let mut world = Lit::new(&lights(0, spots), 0);
        let mut renderer = renderer(world.size, world.size);
        world.settle(&mut renderer, 0.0);
        for frame in 1..=20 {
            world.stores.lights = lights(frame, spots);
            let lamps = world.frame(&mut renderer, 0.0);
            assert!(lamps.settling && lamps.casting == lamps.wanted, "{lamps:?}");
            if frame < 18 {
                continue;
            }
            let shaded = frame_pixels(&mut renderer);
            let mut bare = Lit::new(&lights(frame, spots), 0);
            for light in &mut bare.stores.lights {
                light.shadow_distance = None;
            }
            let mut other = crate::support::renderer(world.size, world.size);
            bare.frame(&mut other, 0.0);
            let apart = apart(&shaded, &frame_pixels(&mut other));
            assert!(apart <= 2, "spots {spots}, frame {frame}: {apart} apart");
            shut_down(other);
        }
        shut_down(renderer);
    }
}

/// A shadow's edge goes on straight where it passes from one of a lamp's faces to the next.
pub(crate) fn a_shadows_edge_crosses_a_lamps_faces_unbroken() {
    const SIZE: u32 = 256;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = matte(&mut stores, Vec3::splat(0.8));
    let square = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(16.0, Vec3::ZERO), &square, 0);
    // The lamp is 3 up, so its faces meet on the floor along x = 3. A plate turned an eighth, 0.8
    // up, casts edges that cross there at a slant.
    let turned = Mat4::from_rotation_y(PI / 4.0) * facing_up(1.6, Vec3::ZERO);
    let plate = Mat4::from_translation(Vec3::new(1.69, 0.8, 0.0)) * turned;
    draws.push_draw(plate, &square, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(3.0, 8.0, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Orthographic {
            height: 6.0,
            near: 1.0,
            far: 20.0,
        },
    };
    // Its reach takes tiles of 128 texels, the coarsest where there's room, whose offset is long.
    let lamp = RenderLight {
        range: Some(5.0),
        ..point(Vec3::new(0.0, 3.0, 0.0), 40.0, 0.0)
    };
    let mut shown = |shadow_distance| {
        stores.lights = vec![RenderLight {
            shadow_distance,
            ..lamp
        }];
        settle_lamps(&mut renderer, &mut stores, viewpoint, &draws, SIZE);
        frame_pixels(&mut renderer)
    };
    let (shaded, bare) = (shown(Some(100.0)), shown(None));
    // How many pixels of column `x`, from the middle down, are in shadow.
    let extent = |x: u32| -> f32 {
        (SIZE / 2..SIZE / 2 + 70)
            .map(|y| {
                let light = |frame: &[u8]| linear_mean(frame, SIZE, [x, y], 0).y;
                1.0 - light(&shaded) / light(&bare)
            })
            .sum()
    };
    // The edges close by a pixel a pixel. x = 3 is between columns 127 and 128.
    let across: Vec<_> = (SIZE / 2 - 6..SIZE / 2 + 14).map(extent).collect();
    let steps: Vec<_> = across.windows(2).map(|pair| pair[0] - pair[1]).collect();
    assert!(across[0] > 20.0, "the plate casts: {across:?}");
    assert!(
        steps.iter().all(|step| (0.5..=1.5).contains(step)),
        "the edge breaks: {steps:?}"
    );
    shut_down(renderer);
}

/// A lamp's light in the fog stops at a plate beside it: the air past the plate is dark, and the
/// air on the lamp's other side as bright as with no plate. The frame also draws the fog's cover.
pub(crate) fn a_lamps_shadow_falls_through_the_fog() {
    const WIDE: [u32; 2] = [96, 64];
    let lit = |plate: bool| {
        let mut renderer = renderer(WIDE[0], WIDE[1]);
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let black = matte(&mut stores, Vec3::ZERO);
        let square = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        let wall = Mat4::from_scale_rotation_translation(
            Vec3::new(80.0, 60.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 0.0, -20.0),
        );
        draws.push_draw(wall, &square, 0);
        if plate {
            // Edge on to the view, a unit to the lamp's right, and larger than what the lamp lights.
            let at = Mat4::from_scale_rotation_translation(
                Vec3::new(12.0, 12.0, 1.0),
                Quat::from_rotation_y(FRAC_PI_2),
                Vec3::new(1.0, 0.0, -8.0),
            );
            draws.push_draw(at, &square, 0);
        }
        stores.lights = vec![point(Vec3::new(0.0, 0.0, -8.0), 60.0, 0.0)];
        let viewpoint = from(Vec3::ZERO, Vec3::NEG_Z, 1.0);
        let viewport = filling(WIDE);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        // The volume blends its light over frames.
        for _ in 0..60 {
            let data = RenderData {
                fog: Some(Fog {
                    density: 0.1,
                    falloff: 0.0,
                    luminance: 0.0,
                    anisotropy: 0.0,
                    ..Fog::default()
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let frame = frame_pixels(&mut renderer);
        let at = |x| {
            linear_mean(
                &frame,
                WIDE[0],
                pixel_of(viewpoint, WIDE, Vec3::new(x, 0.0, -8.0)),
                1,
            )
            .y
        };
        let found = [at(-3.0), at(3.0)];
        shut_down(renderer);
        found
    };
    let [left, right] = lit(false);
    let [beside, past] = lit(true);
    assert!(
        (left / right - 1.0).abs() < 0.05,
        "either side alike: {left} and {right}"
    );
    assert!(
        (beside / left - 1.0).abs() < 0.05,
        "the lamp's own side: {beside} of {left}"
    );
    assert!(past < 0.3 * right, "past the plate: {past} of {right}");
}
