//! GPU tests for shadow maps, kept shadows, meshlets, and shadowed models.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::PI;
use std::path::PathBuf;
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
    AlphaMode, AmbientOcclusion, Antialiasing, Draws, Lod, Lods, Material, Mesh, MeshDraw, Meshes,
    Mipmaps, ModelMesh, ModelVertex, PackedVertex, Projection, Reflections, RenderData,
    RenderLight, Renderer, Sampler, Settings, ShadowDrawn, ShadowMoved, ShadowQuality, SkinVertex,
    SkyImage, Sprite, Tonemapper, ViewMode, Viewpoint,
};

use crate::cycles::{draw_triangles, flat};
use crate::support::*;

/// A white floor and the first `plates` of three unit plates 2 above it, facing up.
///
/// The plates are opaque, masked opaque, and masked transparent. The masked transparent plate draws
/// nothing.
fn floor_and_plates(stores: &mut Stores, plates: usize) -> Draws {
    let square = model_square(&mut stores.meshes);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let masked = AlphaMode::Mask { cutoff: 0.5 };
    let materials = [
        white,
        white,
        Material {
            alpha: masked,
            ..white
        },
        Material {
            base_color: Vec4::new(1.0, 1.0, 1.0, 0.0),
            alpha: masked,
            ..white
        },
    ];
    let mut draws = Draws::default();
    let places = [
        facing_up(20.0, Vec3::ZERO),
        facing_up(1.0, Vec3::new(-2.0, 2.0, -2.5)),
        facing_up(1.0, Vec3::new(-2.0, 2.0, 0.0)),
        facing_up(1.0, Vec3::new(-2.0, 2.0, 2.5)),
    ];
    for (material, place) in materials.iter().zip(places).take(1 + plates) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(place, &draw, 0);
    }
    draws
}

/// [`floor_and_plates`] under a light down 2 for each 1 along +X.
///
/// The opaque plates shadow the floor a unit along +X, and the transparent one shadows none, at
/// each quality. A frame has shadow maps only when shadows are cast: four, of each quality's size.
/// Each map is drawn, sampled, then held and sampled again.
pub(crate) fn shadows_fall_where_their_casters_put_them() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let draws = floor_and_plates(&mut stores, 3);
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    let direction = Vec3::new(1.0, -2.0, 0.0);
    stores.lights = vec![sun(direction, None)];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The sizes of the shadow maps the last frame had.
    let maps = |renderer: &Renderer| -> Vec<[u32; 2]> {
        let maps =
            (renderer.images().iter()).filter(|image| image.name.starts_with("shadow cascade"));
        maps.map(|image| image.size).collect()
    };
    let listing = RenderData {
        list_images: true,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, listing);
    assert_eq!(maps(&renderer), [[0; 2]; 0], "no shadows are cast");
    let lit = frame_pixels(&mut renderer);
    stores.lights = vec![sun(direction, Some(100.0))];
    let qualities = [
        (ShadowQuality::Low, 1024),
        (ShadowQuality::High, 2048),
        (ShadowQuality::VeryHigh, 4096),
    ];
    let frames = qualities.map(|(shadow_quality, side)| {
        for _ in 0..3 {
            let data = RenderData {
                shadow_quality,
                list_images: true,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        assert_eq!(maps(&renderer), [[side; 2]; 4], "{shadow_quality:?}");
        (shadow_quality, frame_pixels(&mut renderer))
    });
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32];
    let floor = pixel_at(&lit, SIZE, at(2.5, 0.0));
    assert!(floor[0] > 100 && floor[0] == floor[2], "{floor:?}");
    let dark = [0, 0, 0, 255];
    for (plate, z) in [-2.5, 0.0, 2.5].into_iter().enumerate() {
        let casts = plate < 2;
        let mut checks = vec![
            ((2.5, z), floor),
            ((-0.4, z), floor),
            ((-1.0, z + 0.6), floor),
            ((-1.0, z - 0.6), floor),
        ];
        for in_shadow in [
            (-1.4, z),
            (-1.0, z),
            (-0.6, z),
            (-1.0, z + 0.4),
            (-1.0, z - 0.4),
        ] {
            checks.push((in_shadow, if casts { dark } else { floor }));
        }
        for ((x, z), expected) in checks {
            for (quality, frame) in &frames {
                let found = pixel_at(frame, SIZE, at(x, z));
                assert!(
                    close(found, expected),
                    "{quality:?}, plate {plate}: the floor at ({x}, {z}) is {found:?}, not \
                     {expected:?}"
                );
            }
        }
    }
    shut_down(renderer);
}

/// Large things cast to ten times the shadows' reach. The floor beside a long wall is shaded to
/// there, before the reach, across it and past it, and lit after, under TAA and without. The lit
/// floor beside the shadow is as light as without shadows. So it is without perspective, where every
/// cascade's box reaches past the shadows' reach.
pub(crate) fn large_things_cast_past_the_shadows_reach() {
    const SIZE: u32 = 256;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let face = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(4000.0, Vec3::ZERO), &face, 0);
    // 20 high along -Z, facing the light, which falls by 1 for each 1 along +X. In lengths of 10, so
    // a map holds only those over the tiles it draws.
    for length in 0..100 {
        let wall = Mat4::from_scale_rotation_translation(
            Vec3::new(10.0, 20.0, 1.0),
            Quat::from_rotation_y(-FRAC_PI_2),
            Vec3::new(0.0, 10.0, -10.0 * length as f32 - 5.0),
        );
        draws.push_draw(wall, &face, 0);
    }
    let seen = |down: f32, projection| Viewpoint {
        position: DVec3::new(10.0, 12.0, 0.0),
        rotation: Quat::from_rotation_x(-down),
        projection,
    };
    let perspective = seen(
        0.15,
        Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    );
    let orthographic = seen(
        0.5,
        Projection::Orthographic {
            height: 100.0,
            near: 0.1,
            far: 600.0,
        },
    );
    // The reach is 50 ahead of the view, whose floor there is 48 along it, and 51 without
    // perspective.
    let views: [(_, &[f32]); 2] = [
        (
            perspective,
            &[
                25.0, 42.0, 44.0, 46.0, 48.0, 50.0, 60.0, 120.0, 200.0, 380.0,
            ],
        ),
        (
            orthographic,
            &[25.0, 44.0, 48.0, 52.0, 60.0, 70.0, 80.0, 90.0, 95.0, 110.0],
        ),
    ];
    let viewport = filling([SIZE, SIZE]);
    let each = views.into_iter().flat_map(|view| {
        [Antialiasing::None, Antialiasing::Taa].map(|antialiasing| (view, antialiasing))
    });
    for ((viewpoint, floor), antialiasing) in each {
        let [lit, shadowed] = [None, Some(50.0)].map(|reach| {
            stores.lights = vec![sun(Vec3::new(1.0, -1.0, 0.0), reach)];
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            for _ in 0..8 {
                let data = RenderData {
                    antialiasing,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            frame_pixels(&mut renderer)
        });
        let light = |frame: &[u8], x: f32, ahead: f32| {
            pixel_at(
                frame,
                SIZE,
                pixel_of(viewpoint, [SIZE; 2], Vec3::new(x, 0.0, -ahead)),
            )[0]
        };
        let what = format!("{antialiasing:?}, {:?}", viewpoint.projection);
        for &ahead in floor {
            let shade = light(&shadowed, 10.0, ahead);
            assert!(shade < 12, "{what}: {shade} in the shade at {ahead}");
            let (open, bare) = (light(&shadowed, 28.0, ahead), light(&lit, 28.0, ahead));
            assert!(
                open.abs_diff(bare) <= 2 && bare > 100,
                "{what}: {open} in the open at {ahead}, not {bare}"
            );
        }
        if matches!(viewpoint.projection, Projection::Perspective { .. }) {
            let past = light(&shadowed, 10.0, 540.0);
            assert!(past > 100, "{what}: {past} past the farther reach");
        }
    }
    shut_down(renderer);
}

/// Low shadows leave out a caster of a few of their maps' texels, and keep a larger one beside it.
/// High ones keep both.
///
/// The view sees far below the floor, so its maps' texels are a tenth of a unit wide.
pub(crate) fn low_shadows_leave_out_what_is_too_small_to_show() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let mut draws = floor_and_plates(&mut stores, 1);
    let square = model_square(&mut stores.meshes);
    let material = stores.materials.add(&Material::default());
    let small = MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
    // Scaled alike each way, because its sphere is bounded by its longest axis.
    let turned = Quat::from_rotation_x(-FRAC_PI_2);
    let at = Vec3::new(-2.0, 2.0, 0.0);
    let placed = Mat4::from_scale_rotation_translation(Vec3::splat(0.4), turned, at);
    draws.push_draw(placed, &small, 0);
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 401.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(400.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let at = |x: f32, z: f32| [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32];
    for (shadow_quality, cast) in [(ShadowQuality::Low, false), (ShadowQuality::High, true)] {
        for _ in 0..3 {
            let data = RenderData {
                shadow_quality,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let frame = frame_pixels(&mut renderer);
        let [floor, plate, small] = [(2.5, 0.0), (-1.0, -2.5), (-1.0, 0.0)]
            .map(|(x, z)| i32::from(pixel_at(&frame, SIZE, at(x, z))[0]));
        assert!(floor > 100, "{shadow_quality:?}: a floor of {floor}");
        assert!(plate < floor / 2, "{shadow_quality:?}: the plate's {plate}");
        let shaded = small < floor - 30;
        assert_eq!(shaded, cast, "{shadow_quality:?}: the small one's {small}");
    }
    shut_down(renderer);
}

/// A cut sprite's shadow is as it is at the view's own size at any render scale, because the maps'
/// pixels are the maps' own.
///
/// The sprite's alpha is a checkerboard of single texels. Its map shows it at a coarser level,
/// where it's whole. At a level biased as the view's, it would have holes.
pub(crate) fn a_cut_sprites_shadow_is_the_same_at_any_render_scale() {
    const SIZE: u32 = 128;
    const TEXELS: u32 = 1024;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let mut draws = floor_and_plates(&mut stores, 0);
    let alphas: Vec<u8> = (0..TEXELS * TEXELS)
        .flat_map(|i| {
            let held = (i % TEXELS + i / TEXELS).is_multiple_of(2);
            [255, 255, 255, if held { 255 } else { 0 }]
        })
        .collect();
    let alphas = (stores.textures)
        .add("fine alphas", [TEXELS; 2], &alphas, Mipmaps::Averaged)
        .expect("a texture");
    let sprite = Sprite {
        texture: Some(alphas),
        cutoff: Some(0.45),
        ..Sprite::default()
    };
    let caster = (facing_up(2.0, Vec3::new(-2.0, 2.0, 0.0)), sprite, 0, None);
    draws.extend_cut_sprites(&mut stores.shaders, [caster].into_iter());
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The floor right of the sprite, in its shadow, which is a unit along +X.
    let [x, z] = [64 - 8, 64];
    for render_scale in [1.0, 0.5, 0.25] {
        for _ in 0..3 {
            let data = RenderData {
                render_scale,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let shown = pixel_at(&frame_pixels(&mut renderer), SIZE, [x, z]);
        assert!(shown[0] < 12, "in the shadow at {render_scale}: {shown:?}");
    }
    shut_down(renderer);
}

/// A view with nothing that casts makes no shadow maps, though its light would cast, and shades as
/// with them.
///
/// Lit sprites that blend take the light's shadows but cast none. An opaque square far past the
/// view's side brings the maps, and changes no pixel. Removed, the maps go again.
pub(crate) fn shadow_maps_wait_for_a_caster() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let lit = Sprite {
        lit: true,
        ..Sprite::default()
    };
    let lying = Mat4::from_rotation_x(-FRAC_PI_2);
    let mut without = Draws::default();
    without.push_sprite(lying, lit);
    let mut with = Draws::default();
    with.push_sprite(lying, lit);
    let aside = Mat4::from_translation(Vec3::new(50.0, 0.0, 0.0));
    with.push(square, flat, aside, Vec4::ONE);
    stores.lights = vec![sun(Vec3::new(0.2, -1.0, 0.0), Some(20.0))];
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 2.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &with);
    let mut frame = |draws| {
        let data = RenderData {
            list_images: true,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        let maps = (renderer.images().iter())
            .filter(|image| image.name.starts_with("shadow cascade"))
            .count();
        (frame_pixels(&mut renderer), maps)
    };
    let (shadowed, maps) = frame(&with);
    assert_eq!(maps, 4, "a caster has maps");
    let middle = pixel_at(&shadowed, SIZE, [SIZE / 2; 2]);
    assert!(middle[0] > 100, "the sprite is lit: {middle:?}");
    let (alone, maps) = frame(&without);
    assert_eq!(maps, 0, "nothing casts");
    assert!(
        alone == shadowed,
        "the sprite shades otherwise without maps"
    );
    shut_down(renderer);
}

/// Cut sprites cast shadows cut out like them, and lit sprites take shadows, under a light down 2
/// for each 1 along +X, seen from above.
///
/// - A cut sprite standing on the floor, facing the light's way, shadows the floor a half unit
///   along +X, except where its texture's top left texel is transparent.
/// - A lit sprite lying on the floor takes a cut sprite's shadow, and is lit past it.
/// - A sprite that blends casts none.
pub(crate) fn sprites_cast_and_take_shadows() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let mut draws = floor_and_plates(&mut stores, 0);
    // White but for its top left texel, which is transparent.
    let mut texels = [255; 16];
    texels[..4].copy_from_slice(&[0; 4]);
    let holed = stores.textures.add("holed", [2, 2], &texels, Mipmaps::None);
    let holed = holed.expect("a texture");
    let standing = |x: f32, z: f32| {
        Mat4::from_rotation_translation(Quat::from_rotation_y(FRAC_PI_2), Vec3::new(x, 0.5, z))
    };
    let cut = Sprite {
        texture: Some(holed),
        sampler: Sampler::NearestClamp,
        lit: true,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let whole = Sprite {
        texture: None,
        ..cut
    };
    let sprites = [
        (standing(-2.0, 0.0), cut, 0, None),
        (standing(1.0, 2.0), whole, 0, None),
    ];
    draws.extend_cut_sprites(&mut stores.shaders, sprites.into_iter());
    // Blending, it casts nothing.
    draws.push_sprite(
        standing(1.0, -2.0),
        Sprite {
            cutoff: None,
            ..whole
        },
    );
    // Lying on the floor, from x 1 to 2, under the second's shadow.
    let lying = Mat4::from_rotation_translation(
        Quat::from_rotation_x(-FRAC_PI_2),
        Vec3::new(1.5, 0.01, 2.0),
    );
    draws.push_sprite(
        lying,
        Sprite {
            lit: true,
            ..Sprite::default()
        },
    );
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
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
    let floor = at(-1.0, 0.0);
    assert!(floor[0] > 100 && floor[0] == floor[2], "{floor:?}");
    let dark = [0, 0, 0, 255];
    let checks = [
        // The cut sprite's shadow, but for its hole.
        ((-1.875, -0.25), dark),
        ((-1.875, 0.25), dark),
        ((-1.625, -0.25), dark),
        ((-1.625, 0.25), floor),
        ((-1.25, 0.0), floor),
        // The lit sprite, in the shadow and past it.
        ((1.25, 2.0), dark),
        ((1.75, 2.0), floor),
        // Past the sprite that blends.
        ((1.25, -2.0), floor),
    ];
    for ((x, z), expected) in checks {
        let found = at(x, z);
        assert!(
            close(found, expected),
            "at ({x}, {z}), {found:?}, not {expected:?}"
        );
    }
    compare("sprite_shadows", SIZE, SIZE, &frame);
}

/// [`floor_and_plates`]'s plate seen from above, with its cascade's texels 2 pixels across.
///
/// Moved a pixel along X, the view shows every pixel a pixel over, shadow edges too, because the
/// texels stay put in the world.
pub(crate) fn shadows_hold_still_as_the_view_moves() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let draws = floor_and_plates(&mut stores, 1);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.7), Some(1000.0))];
    let viewport = filling([SIZE, SIZE]);
    let [before, after] = [0.0, 1.0 / 16.0].map(|x| {
        let viewpoint = looking_down(Vec3::new(x, 5.0, 0.0), 8.0, 1001.0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        frame_pixels(&mut renderer)
    });
    let between = (before.as_chunks::<4>().0.iter())
        .filter(|pixel| pixel[0] > 8 && pixel[0] < 120)
        .count();
    assert!(between > 20, "{between} pixels of the shadow's edges");
    for y in 0..SIZE {
        for x in 0..SIZE - 1 {
            let (was, is) = (
                pixel_at(&before, SIZE, [x + 1, y]),
                pixel_at(&after, SIZE, [x, y]),
            );
            assert!(
                was.iter().zip(is).all(|(&a, b)| a.abs_diff(b) <= 2),
                "({x}, {y}) shows {is:?}, where the frame before showed {was:?} a pixel over"
            );
        }
    }
    shut_down(renderer);
}

/// The kept shadow maps' tests' world: a white floor 80 across under a slanted sun, and plates
/// over it, facing up, which are the scene's or draws.
struct Plated {
    stores: Stores,
    plate: MeshDraw,
    in_scene: bool,
}

impl Plated {
    const SIZE: u32 = 128;

    fn new(in_scene: bool) -> Self {
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let white = Material {
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        };
        let material = stores.materials.add(&white);
        let plate =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        stores.lights = vec![sun(Vec3::new(0.5, -1.0, 0.3), Some(40.0))];
        Self {
            stores,
            plate,
            in_scene,
        }
    }

    /// Where the twelve plates hang at first: four rows of three, 0.6 to 1.6 over the floor.
    fn places() -> Vec<Option<Vec3>> {
        let place = |i: u32| {
            let (column, row) = ((i % 4) as f32, (i / 4) as f32);
            Vec3::new(
                -6.0 + 5.0 * column,
                0.6 + 0.5 * (i % 3) as f32,
                6.0 - 6.0 * row,
            )
        };
        (0..12).map(|i| Some(place(i))).collect()
    }

    /// Puts each plate at its place of `places`, or takes it away for `None`. Returns the draws of
    /// a frame of the world: the floor, and the plates unless they're the scene's.
    fn place(&mut self, places: &[Option<Vec3>]) -> Draws {
        let mut draws = Draws::default();
        draws.push_draw(facing_up(80.0, Vec3::ZERO), &self.plate, 0);
        for (i, at) in places.iter().enumerate() {
            let slot = 1 + i as u32;
            match (at, self.in_scene) {
                (Some(at), true) => {
                    let id = u64::from(slot) + 1;
                    (self.stores.scene).set(slot, facing_up(1.5, *at), &self.plate, id);
                }
                (Some(at), false) => draws.push_draw(facing_up(1.5, *at), &self.plate, 0),
                (None, true) => self.stores.scene.remove(slot),
                (None, false) => {}
            }
        }
        draws
    }

    /// The view from `step` steps along a walk over the plates, turning as it goes.
    fn walking(step: f32) -> Viewpoint {
        Viewpoint {
            position: DVec3::new(
                -8.0 + 0.5 * f64::from(step),
                2.5,
                10.0 - 0.45 * f64::from(step),
            ),
            rotation: Quat::from_rotation_y(-0.7 + 0.02 * step) * Quat::from_rotation_x(-0.4),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        }
    }

    /// What a renderer that kept nothing shows of `places` from `viewpoint`.
    fn fresh(in_scene: bool, places: &[Option<Vec3>], viewpoint: Viewpoint) -> Vec<u8> {
        let mut world = Self::new(in_scene);
        let draws = world.place(places);
        let mut renderer = renderer(Self::SIZE, Self::SIZE);
        let viewport = filling([Self::SIZE; 2]);
        settle(
            &mut renderer,
            &mut world.stores,
            viewport,
            viewpoint,
            &draws,
        );
        let frame = frame_pixels(&mut renderer);
        shut_down(renderer);
        frame
    }
}

/// What the last frame did with each shadow map of what holds still, for a renderer that cast
/// shadows in it.
fn shadows_drawn(renderer: &Renderer) -> [ShadowDrawn; 5] {
    renderer.shadows_drawn().expect("the frame cast shadows")
}

/// What it did with each shadow map of what moves: the tiles it copied and those it drew over.
/// `None` where nothing moves over a cascade.
fn shadows_moved(renderer: &Renderer) -> [Option<(u32, u32)>; 4] {
    let moved = renderer.shadows_moved().expect("the frame cast shadows");
    moved.map(|moved| moved.map(|ShadowMoved { copied, drawn }| (copied, drawn)))
}

/// The frames a scene's instance holds still for before the shadow maps of what holds still take
/// it in: `STILL_AFTER` in `src/mesh/casters.rs`.
const STILL_AFTER: usize = 32;

/// How many pixels of two frames are more than 2 levels apart in a channel.
fn pixels_apart(a: &[u8], b: &[u8]) -> usize {
    let pixels = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0);
    pixels
        .filter(|(a, b)| a.iter().zip(*b).any(|(&a, &b)| a.abs_diff(b) > 2))
        .count()
}

/// How many pixels of a frame are darker than the lit floor and the cleared sky: shadows, and
/// what faces away from the light.
fn pixels_shaded(frame: &[u8]) -> usize {
    let pixels = frame.as_chunks::<4>().0.iter();
    pixels.filter(|pixel| pixel[0] < 100).count()
}

/// Checks that `kept`, a frame `size` pixels square of a renderer that keeps its shadow maps,
/// shows what `fresh` does, a frame of one that kept nothing.
///
/// No pixel is more than 8 levels apart in a channel, and at most 8 pixels are more than 2 apart.
/// A shadow missing or left behind is off by a hundred levels over many pixels. A few pixels on
/// shadows' edges differ by 3 levels between any two renderers that drew different frames before,
/// whether they keep their maps or not: through the visibility buffer, on an Apple M5 Max, 1 or 2
/// pixels do.
///
/// A mismatch writes both as `<what>-<process ID>.kept.png` and `.fresh.png` in
/// `CARGO_TARGET_TMPDIR`.
fn shadows_match(what: &str, size: u32, kept: &[u8], fresh: &[u8]) {
    let (apart, most) = (pixels_apart(kept, fresh), self::apart(kept, fresh));
    if apart <= 8 && most <= 8 {
        return;
    }
    let name = what.replace([' ', ',', ':', '.'], "_");
    let written = [("kept", kept), ("fresh", fresh)].map(|(which, pixels)| {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{name}-{}.{which}.png", std::process::id()));
        write_png(&path, size, size, pixels);
        path
    });
    panic!(
        "{what}: {apart} pixels of kept shadows differ from fresh ones, by up to {most} levels; \
         the frames are at {} and {}",
        written[0].display(),
        written[1].display()
    );
}

/// A view that walks and turns over [`Plated`]'s plates draws its shadow maps in parts, never
/// afresh, and shows what a renderer that kept nothing shows from the same place.
///
/// The walk takes the nearest cascades' boxes round their maps' edges several times. A view that
/// stands still draws nothing of its maps. A view that creeps draws nothing on most frames: a map
/// is drawn once the view has moved a tile's width, and then a tile past what the view needs.
pub(crate) fn kept_shadows_show_as_fresh_ones_while_the_view_moves() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let places = Plated::places();
    for in_scene in [true, false] {
        let mut world = Plated::new(in_scene);
        let draws = world.place(&places);
        let mut renderer = renderer(SIZE, SIZE);
        let start = Plated::walking(0.0);
        settle(&mut renderer, &mut world.stores, viewport, start, &draws);
        // Drawn afresh as its assets came, then whole to keep, then held.
        let mut still = Vec::new();
        for _ in 0..3 {
            render_without_ui(&mut renderer, world.stores.data(viewport, start, &draws));
            still.push(frame_pixels(&mut renderer));
        }
        assert_eq!(renderer.shadows_drawn(), Some([ShadowDrawn::Held; 5]));
        assert!(still[1] == still[2], "a held map shows as the frame before");
        let (mut parts, mut wholes, mut most) = (0, 0, 0);
        for step in 1..=40 {
            let viewpoint = Plated::walking(step as f32);
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, viewpoint, &draws),
            );
            let drawn = renderer.shadows_drawn().expect("the frame cast shadows");
            for (cascade, drawn) in drawn.into_iter().enumerate() {
                match drawn {
                    ShadowDrawn::Afresh => panic!("step {step} drew map {cascade} afresh"),
                    ShadowDrawn::Whole(_) => wholes += 1,
                    ShadowDrawn::Part(tiles) => {
                        parts += 1;
                        most = most.max(tiles);
                    }
                    ShadowDrawn::Held => {}
                }
            }
            if step % 8 != 0 {
                continue;
            }
            let kept = frame_pixels(&mut renderer);
            let fresh = Plated::fresh(in_scene, &places, viewpoint);
            let shaded = pixels_shaded(&kept);
            assert!(shaded > 200, "step {step} shows {shaded} pixels of shadow");
            let what = format!("walked {step} steps, plates in the scene {in_scene}");
            shadows_match(&what, SIZE, &kept, &fresh);
        }
        // A step moves the nearest box by two or three tiles, of 32 across.
        assert!(
            parts >= 100 && wholes <= 4 && most < 400,
            "{parts} maps drawn in part, of at most {most} tiles, and {wholes} whole"
        );
        // A fiftieth of a step a frame is a tenth of the nearest map's tile.
        let (mut still, mut parts) = (0, 0);
        let creeping = |frame: u32| Plated::walking(40.0 + frame as f32 / 50.0);
        for frame in 1..=40 {
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, creeping(frame), &draws),
            );
            let drawn = shadows_drawn(&renderer);
            still += usize::from(drawn == [ShadowDrawn::Held; 5]);
            for (cascade, drawn) in drawn.into_iter().enumerate() {
                match drawn {
                    ShadowDrawn::Held => {}
                    ShadowDrawn::Part(_) => parts += 1,
                    other => panic!("creeping, frame {frame} drew map {cascade}: {other:?}"),
                }
            }
        }
        assert!(
            still >= 24 && (1..=40).contains(&parts),
            "creeping, {still} of 40 frames drew no map, and the rest {parts} in part"
        );
        let kept = frame_pixels(&mut renderer);
        let fresh = Plated::fresh(in_scene, &places, creeping(40));
        let what = format!("crept 40 frames, plates in the scene {in_scene}");
        shadows_match(&what, SIZE, &kept, &fresh);
        shut_down(renderer);
    }
}

/// A plate that moves, goes and comes back takes its shadow with it, whether it's the scene's or
/// a draw. Each frame shows what a renderer that kept nothing shows.
///
/// - The scene's plate is drawn over a copy of the tiles under it. The maps of what holds still
///   are drawn only as it leaves them, where it stood, and as it comes to hold still again.
/// - A draw's plate is drawn into the maps of what holds still, a few tiles where it was and
///   where it is: each frame makes the draws anew.
pub(crate) fn kept_shadows_follow_what_moves() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    for in_scene in [true, false] {
        let mut world = Plated::new(in_scene);
        let mut places = Plated::places();
        let mut draws = world.place(&places);
        let mut renderer = renderer(SIZE, SIZE);
        settle(
            &mut renderer,
            &mut world.stores,
            viewport,
            viewpoint,
            &draws,
        );
        // Long enough for the scene's plates, set as the world began, to hold still.
        for _ in 0..STILL_AFTER + 3 {
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, viewpoint, &draws),
            );
        }
        assert_eq!(renderer.shadows_drawn(), Some([ShadowDrawn::Held; 5]));
        assert_eq!(shadows_moved(&renderer), [None; 4]);
        let unmoved = frame_pixels(&mut renderer);
        // The plate ahead of the view, sliding, then gone, then back where it began.
        let first = places[5].expect("every plate hangs at first");
        let moves = (1..=6)
            .map(|frame| Some(first + Vec3::new(0.35, 0.05, 0.2) * frame as f32))
            .chain([None, Some(first)]);
        for (frame, at) in moves.enumerate() {
            places[5] = at;
            draws = world.place(&places);
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, viewpoint, &draws),
            );
            let drawn = renderer.shadows_drawn().expect("the frame cast shadows");
            let tiles = drawn.map(|drawn| match drawn {
                ShadowDrawn::Held => 0,
                ShadowDrawn::Part(tiles) => tiles,
                other => panic!("frame {frame} drew a map as {other:?}"),
            });
            let moved = shadows_moved(&renderer);
            let what = format!("frame {frame} drew {tiles:?} tiles, and of what moves {moved:?}");
            // The plate's sphere covers a fifth of the nearest map's side.
            let some = tiles.iter().any(|&tiles| tiles > 0);
            assert!(tiles.iter().all(|&tiles| tiles <= 400), "{what}");
            let over = moved.iter().flatten();
            match (in_scene, frame) {
                (false, _) => assert!(some && moved == [None; 4], "{what}"),
                // It leaves the still maps, and every map it's over takes all its still map
                // holds. So does every map as it comes back.
                (true, 0 | 7) => {
                    assert_eq!(some, frame == 0, "{what}");
                    assert!(over.clone().any(|&(_, drawn)| drawn > 0), "{what}");
                    assert!(over.clone().all(|&(copied, _)| copied > 100), "{what}");
                }
                // Gone, nothing moves.
                (true, 6) => assert!(!some && moved == [None; 4], "{what}"),
                (true, _) => {
                    assert!(!some && over.clone().any(|&(_, drawn)| drawn > 0), "{what}");
                    assert!(over.clone().all(|&(copied, _)| copied <= 400), "{what}");
                }
            }
            let kept = frame_pixels(&mut renderer);
            let fresh = Plated::fresh(in_scene, &places, viewpoint);
            let what = format!("moved in frame {frame}, plates in the scene {in_scene}");
            shadows_match(&what, SIZE, &kept, &fresh);
        }
        let back = frame_pixels(&mut renderer);
        shadows_match("the plate back where it began", SIZE, &back, &unmoved);
        // Left where it is, it costs nothing, and comes to hold still: the still maps take it
        // in, once, and then nothing moves.
        let mut taken = 0;
        for frame in 0..STILL_AFTER + 2 {
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, viewpoint, &draws),
            );
            let drawn = shadows_drawn(&renderer);
            let moved = shadows_moved(&renderer);
            let held = drawn == [ShadowDrawn::Held; 5];
            taken += usize::from(!held);
            assert!(
                held || (in_scene && moved == [None; 4]),
                "left alone, frame {frame}: {drawn:?}, and of what moves {moved:?}"
            );
            let nothing = moved.iter().flatten().all(|&moved| moved == (0, 0));
            assert!(nothing, "left alone, frame {frame}: {moved:?}");
        }
        assert_eq!(taken, usize::from(in_scene));
        assert_eq!(shadows_moved(&renderer), [None; 4]);
        let settled = frame_pixels(&mut renderer);
        shadows_match("the plate holding still again", SIZE, &settled, &unmoved);
        shut_down(renderer);
    }
}

/// A plate that steps aside once comes to hold still while another plate of its run circles over
/// it. The maps of what holds still take the first in, in the frame it has held still for
/// [`STILL_AFTER`] frames, and are drawn in no other frame after the two left them. Every frame
/// round that one shows what a renderer that kept nothing shows.
///
/// The circling plate's sphere is over the first's tiles, so each frame copies them and draws over
/// them what the culling finds moving there. The culling finds what moves by each instance's own
/// record, so it must take the first plate as still from the frame the renderer does, not before
/// and not after.
pub(crate) fn kept_shadows_take_in_what_comes_to_hold_still() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    let mut world = Plated::new(true);
    let mut places = Plated::places();
    let draws = world.place(&places);
    let mut renderer = renderer(SIZE, SIZE);
    settle(
        &mut renderer,
        &mut world.stores,
        viewport,
        viewpoint,
        &draws,
    );
    for _ in 0..STILL_AFTER + 3 {
        render_without_ui(
            &mut renderer,
            world.stores.data(viewport, viewpoint, &draws),
        );
    }
    assert_eq!(shadows_moved(&renderer), [None; 4]);
    let first = places[5].expect("every plate hangs at first");
    let stepped = first + Vec3::new(0.35, 0.05, 0.2);
    let circling = |frame: usize| {
        let turn = frame as f32 * 0.4;
        let round = Vec3::new(math::libm::cosf(turn), 0.0, math::libm::sinf(turn));
        stepped + Vec3::new(0.0, 0.7, 0.0) + 0.5 * round
    };
    for frame in 0..=STILL_AFTER + 3 {
        places[5] = Some(stepped);
        places[6] = Some(circling(frame));
        let draws = world.place(&places);
        render_without_ui(
            &mut renderer,
            world.stores.data(viewport, viewpoint, &draws),
        );
        let (drawn, moved) = (shadows_drawn(&renderer), shadows_moved(&renderer));
        let what = format!("frame {frame}: {drawn:?}, and of what moves {moved:?}");
        let part = (drawn.iter()).any(|drawn| matches!(drawn, ShadowDrawn::Part(1..)));
        let rest =
            (drawn.iter()).all(|drawn| matches!(drawn, ShadowDrawn::Held | ShadowDrawn::Part(_)));
        // Both leave the still maps in frame 0, where the first plate is set for the last time.
        assert_eq!(part, frame == 0 || frame == STILL_AFTER, "{what}");
        assert!(rest, "{what}");
        assert!(
            moved.iter().flatten().any(|&(_, drawn)| drawn > 0),
            "{what}"
        );
        if frame + 3 >= STILL_AFTER {
            let kept = frame_pixels(&mut renderer);
            let fresh = Plated::fresh(true, &places, viewpoint);
            let what = format!("a plate held still for {frame} frames beside one that circles");
            shadows_match(&what, SIZE, &kept, &fresh);
        }
    }
    shut_down(renderer);
}

/// A skinned strip standing on a floor bends at its middle joint, its instance staying put. Its
/// shadow bends with it: the frame draws it over a copy of a few tiles of the maps it's over,
/// draws none of what holds still, and shows what a renderer that kept nothing shows. Posed the
/// same again, it draws nothing.
pub(crate) fn kept_shadows_follow_a_skin() {
    const SIZE: u32 = 128;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 6.0),
        rotation: Quat::from_rotation_x(-0.3),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    // A world, and its draws with the strip's top joint turned by `bend`.
    let world = || {
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        // The strip of `skinned_meshes_move_with_their_joints`, a unit wide.
        let rows = [-1.0, -0.5, 0.0, 0.5, 1.0];
        let (mut vertices, mut skin) = (Vec::new(), Vec::new());
        for (row, y) in rows.into_iter().enumerate() {
            let weights = match row {
                0 | 1 => [1.0, 0.0, 0.0, 0.0],
                2 => [0.5, 0.5, 0.0, 0.0],
                _ => [0.0, 1.0, 0.0, 0.0],
            };
            for x in [-0.5, 0.5] {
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
        let strip = stores
            .meshes
            .add_model("standing strip", &strip)
            .expect("a mesh");
        let white = Material {
            workflow: metallic(0.0, 1.0),
            double_sided: true,
            ..Material::default()
        };
        let material = stores.materials.add(&white);
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, material, materials, shaders);
        let strip_draw = MeshDraw::with_material(strip, material, materials, shaders);
        stores.lights = vec![sun(Vec3::new(0.6, -1.0, -0.2), Some(40.0))];
        let draws = move |bend: f32| {
            let mut draws = Draws::default();
            draws.push_draw(facing_up(80.0, Vec3::ZERO), &floor, 0);
            // Standing on the floor, facing the view.
            draws.push_draw(
                Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
                &strip_draw,
                0,
            );
            draws.skin(strip, [Mat4::IDENTITY, Mat4::from_rotation_z(bend)]);
            draws
        };
        (stores, draws)
    };
    let fresh = |bend: f32| {
        let (mut stores, draws) = world();
        let draws = draws(bend);
        let mut renderer = renderer(SIZE, SIZE);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        // A mesh is posed from the frame after it arrives, which draws the maps afresh again.
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Afresh; 5]);
        let frame = frame_pixels(&mut renderer);
        shut_down(renderer);
        frame
    };
    let (mut stores, draws) = world();
    let mut renderer = renderer(SIZE, SIZE);
    let straight = draws(0.0);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &straight);
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &straight));
    }
    assert_eq!(renderer.shadows_drawn(), Some([ShadowDrawn::Held; 5]));
    // A skinned mesh moves whether or not it's posed anew, so its maps hold it apart.
    let over = shadows_moved(&renderer);
    assert!(over.iter().any(Option::is_some), "{over:?}");
    assert!(
        over.iter().flatten().all(|&moved| moved == (0, 0)),
        "{over:?}"
    );
    let unbent = frame_pixels(&mut renderer);
    for bend in [0.4, 0.9] {
        let bent = draws(bend);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &bent));
        let (drawn, moved) = (shadows_drawn(&renderer), shadows_moved(&renderer));
        let tiles = moved.iter().flatten();
        assert!(
            drawn == [ShadowDrawn::Held; 5]
                && tiles.clone().any(|&(_, drawn)| drawn > 0)
                && tiles
                    .clone()
                    .all(|&(copied, drawn)| drawn <= copied && copied <= 200),
            "bent by {bend}: {drawn:?}, and of what moves {moved:?}"
        );
        let kept = frame_pixels(&mut renderer);
        let changed = pixels_apart(&kept, &unbent);
        assert!(changed > 50, "bent by {bend}, {changed} pixels changed");
        shadows_match(
            &format!("a strip bent by {bend}"),
            SIZE,
            &kept,
            &fresh(bend),
        );
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &bent));
        assert_eq!(renderer.shadows_drawn(), Some([ShadowDrawn::Held; 5]));
        assert_eq!(shadows_moved(&renderer), over, "posed the same again");
    }
    shut_down(renderer);
}

/// A frame whose light turns, whose maps change size, whose origin moves or that a mesh comes in
/// draws every shadow map afresh, as does each frame while the mesh is on its way to the GPU. The
/// frame after draws them whole to keep, and the next holds them. Each shows what a renderer that
/// kept nothing shows. That holds for the penumbra of what stands far nearer the light than the
/// view.
pub(crate) fn kept_shadows_are_drawn_afresh_when_all_may_have_changed() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    let places = Plated::places();
    let mut world = Plated::new(true);
    let draws = world.place(&places);
    let mut renderer = renderer(SIZE, SIZE);
    settle(
        &mut renderer,
        &mut world.stores,
        viewport,
        viewpoint,
        &draws,
    );
    // The frame its assets arrived in drew the maps afresh.
    assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Afresh; 5]);
    let first = frame_pixels(&mut renderer);
    let shaded = pixels_shaded(&first);
    assert!(shaded > 200, "{shaded} pixels of shadow");
    // Renders a frame after `change`, and checks that it and the frames after draw the maps afresh
    // while anything streams, then whole, then not at all, the last three showing the same.
    let mut afresh = |world: &mut Plated, what: &str, change: &dyn Fn(&mut RenderData<'_>)| {
        let mut frames = Vec::new();
        let mut expected = "afresh";
        loop {
            let mut data = world.stores.data(viewport, viewpoint, &draws);
            change(&mut data);
            render_without_ui(&mut renderer, data);
            let drawn = renderer.shadows_drawn().expect("the frame cast shadows");
            let all = |is: fn(&ShadowDrawn) -> bool| drawn.iter().all(is);
            let as_expected = match expected {
                "afresh" => all(|drawn| *drawn == ShadowDrawn::Afresh),
                "whole" => all(|drawn| matches!(drawn, ShadowDrawn::Whole(1..))),
                _ => all(|drawn| *drawn == ShadowDrawn::Held),
            };
            assert!(as_expected, "{what}: {drawn:?}, not {expected}");
            frames.push(frame_pixels(&mut renderer));
            // A GPU with a transfer queue copies a mesh over a frame or more after it comes.
            expected = match expected {
                "afresh" if !renderer.streaming().is_empty() => {
                    assert!(
                        frames.len() < 200,
                        "{what}: still streaming after 200 frames"
                    );
                    "afresh"
                }
                "afresh" => "whole",
                "whole" => "held",
                _ => break,
            };
        }
        let [.., fresh, whole, held] = &frames[..] else {
            unreachable!("three frames or more");
        };
        shadows_match(what, SIZE, whole, fresh);
        assert!(
            whole == held,
            "{what}: a held map shows as the frame before"
        );
        fresh.clone()
    };
    let very_high = afresh(&mut world, "larger maps", &|data| {
        data.shadow_quality = ShadowQuality::VeryHigh;
    });
    assert!(pixels_apart(&very_high, &first) > 0, "sharper shadows show");
    // The origin elsewhere: the maps' texels are placed from it.
    let by = DVec3::new(7.5, 0.0, -3.25);
    afresh(&mut world, "another origin", &|data| {
        data.shadow_quality = ShadowQuality::VeryHigh;
        data.origin = by;
    });
    // A light a little turned.
    world.stores.lights = vec![sun(Vec3::new(0.5, -1.0, 0.35), Some(40.0))];
    let turned = afresh(&mut world, "a turned light", &|data| {
        data.shadow_quality = ShadowQuality::VeryHigh;
        data.origin = by;
    });
    assert!(pixels_apart(&turned, &very_high) > 0, "the shadows turned");
    // A mesh nothing draws yet: what casts may change by more than the scene tells.
    square(&mut world.stores.meshes);
    afresh(&mut world, "a mesh came", &|data| {
        data.shadow_quality = ShadowQuality::VeryHigh;
        data.origin = by;
    });
    // A plate 40 up the light's way, whose penumbra is as wide in maps drawn afresh as in kept ones.
    let way = Vec3::new(0.5, -1.0, 0.35).normalize();
    let high = facing_up(6.0, Vec3::new(-2.0, 0.0, 0.0) - way * 40.0);
    (world.stores.scene).set(100, high, &world.plate, 101);
    world.stores.lights = vec![RenderLight {
        size: math::to_radians(1.0),
        ..sun(way, Some(40.0))
    }];
    let high = afresh(&mut world, "a high plate under a wide light", &|data| {
        data.origin = by;
    });
    assert!(
        pixels_apart(&high, &turned) > 200,
        "its shadow falls in view"
    );
    shut_down(renderer);
}

/// A game's shader may move its vertices by the frame's time, so what it draws casts anew each
/// frame: a still frame draws a square drawn by one over a copy of the tiles under it, in the maps
/// it's over, and draws nothing of what holds still. Without the square, nothing moves.
pub(crate) fn kept_shadows_are_drawn_each_frame_under_a_games_shader() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    let mut world = Plated::new(true);
    let plates = world.place(&Plated::places());
    let flat = flat_shader(&mut world.stores.shaders);
    // A unit square with its sphere: one without bounds would cast over every tile.
    let corners = [
        [-0.5, -0.5, 0.0],
        [0.5, -0.5, 0.0],
        [0.5, 0.5, 0.0],
        [-0.5, 0.5, 0.0_f32],
    ];
    let lods = Lods {
        levels: vec![Lod {
            start: 0,
            count: 6,
            error: 0.0,
        }],
        center: Vec3::ZERO,
        radius: 0.75,
    };
    let square = (world.stores.meshes)
        .add_lods("bounded square", &corners, &[0, 1, 2, 2, 3, 0], lods)
        .expect("a mesh");
    let mut with = world.place(&Plated::places());
    let over =
        Mat4::from_translation(Vec3::new(-1.0, 1.2, 3.0)) * Mat4::from_rotation_x(-FRAC_PI_2);
    with.push(square, flat, over, Vec4::ONE);
    let mut renderer = renderer(SIZE, SIZE);
    settle(&mut renderer, &mut world.stores, viewport, viewpoint, &with);
    // Long enough for the scene's plates to hold still, so only the square moves.
    for _ in 0..STILL_AFTER + 2 {
        render_without_ui(&mut renderer, world.stores.data(viewport, viewpoint, &with));
    }
    for frame in 0..3 {
        render_without_ui(&mut renderer, world.stores.data(viewport, viewpoint, &with));
        let (drawn, moved) = (shadows_drawn(&renderer), shadows_moved(&renderer));
        let tiles = moved.iter().flatten();
        assert!(
            drawn == [ShadowDrawn::Held; 5]
                && tiles.clone().any(|&(_, drawn)| drawn > 0)
                && tiles
                    .clone()
                    .all(|&(copied, drawn)| drawn == copied && copied <= 300),
            "frame {frame}: {drawn:?}, and of what moves {moved:?}"
        );
    }
    let shadowed = frame_pixels(&mut renderer);
    // Gone, nothing moves, and the view reads the maps of what holds still.
    render_without_ui(
        &mut renderer,
        world.stores.data(viewport, viewpoint, &plates),
    );
    assert!(pixels_apart(&frame_pixels(&mut renderer), &shadowed) > 20);
    assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Held; 5]);
    assert_eq!(shadows_moved(&renderer), [None; 4]);
    let fresh = Plated::fresh(true, &Plated::places(), viewpoint);
    let kept = frame_pixels(&mut renderer);
    shadows_match("a game shader's square gone", SIZE, &kept, &fresh);
    shut_down(renderer);
}

/// A view shows a kept shadow map by its name, as a frame lists it, whether the frame draws the
/// map or holds it.
pub(crate) fn a_kept_shadow_map_shows_by_its_name() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    let mut world = Plated::new(true);
    let draws = world.place(&Plated::places());
    let mut renderer = renderer(SIZE, SIZE);
    settle(
        &mut renderer,
        &mut world.stores,
        viewport,
        viewpoint,
        &draws,
    );
    for frame in 0..4 {
        let data = RenderData {
            view_mode: Some(ViewMode::Image("shadow cascade 2")),
            ..world.stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let shown = frame_pixels(&mut renderer);
        let depths = shown.as_chunks::<4>().0.iter();
        let cast = depths.filter(|pixel| pixel[0] > 0).count();
        assert!(
            cast > 100,
            "frame {frame} shows {cast} pixels of the map's depth"
        );
    }
    assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Held; 5]);
    shut_down(renderer);
}

/// A floor under lights 0°, 40°, 70° and 80° from straight down draws as without shadows, in and
/// past every cascade. It shows no shadow acne.
pub(crate) fn surfaces_cast_no_shadows_on_themselves() {
    const SIZE: u32 = 160;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let material = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(400.0, Vec3::ZERO), &floor, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        rotation: Quat::from_rotation_x(math::to_radians(-25.0)),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    for degrees in [0.0_f32, 40.0, 70.0, 80.0] {
        let (sin, cos) = math::libm::sincosf(math::to_radians(degrees));
        // Turned a little, so the light's texels don't line up with the floor's edges.
        let direction = Vec3::new(sin * 0.8, -cos, sin * 0.6);
        let [lit, shadowed] = [None, Some(50.0)].map(|distance| {
            stores.lights = vec![sun(direction, distance)];
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            frame_pixels(&mut renderer)
        });
        let differ = (lit.as_chunks::<4>().0.iter())
            .zip(shadowed.as_chunks::<4>().0)
            .filter(|(a, b)| a.iter().zip(*b).any(|(&a, &b)| a.abs_diff(b) > 1))
            .count();
        assert_eq!(
            differ, 0,
            "{differ} pixels under a light {degrees}° from straight down"
        );
    }
    shut_down(renderer);
}

/// Where a ceiling and a wall that have no thickness meet the wall behind them, no line of sun shows
/// along the joints. The sun that comes in past them still lights that wall below their shadow.
pub(crate) fn thin_walls_let_no_sun_through_their_joints() {
    const SIZE: u32 = 160;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let mut draws = Draws::default();
    let white = Material {
        workflow: metallic(0.0, 1.0),
        double_sided: true,
        ..Material::default()
    };
    // The wall behind, the ceiling and the wall at its side, each a unit square, open in front.
    let quads = [
        [
            Vec3::Z,
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::ONE,
            Vec3::new(0.0, 1.0, 1.0),
        ],
        [
            Vec3::Y,
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::ONE,
            Vec3::new(0.0, 1.0, 1.0),
        ],
        [Vec3::ZERO, Vec3::Z, Vec3::new(0.0, 1.0, 1.0), Vec3::Y],
    ];
    let vertices = flat(quads.iter().map(|quad| (quad, &[Vec2::ZERO; 4])));
    draw_triangles(&mut stores, &mut draws, "thin walls", &vertices, &white);
    // Its first cascade's texels are about a pixel across in the first view.
    stores.lights = vec![sun(Vec3::new(0.3, -0.5, 0.81), Some(50.0))];
    let toward_the_wall = |x: f64, y: f64, z: f64| Viewpoint {
        position: DVec3::new(x, y, z),
        rotation: Quat::from_rotation_y(PI),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    // Beside the corner that the three share, all of it in shadow.
    let corner = toward_the_wall(0.2, 0.8, 0.6);
    settle(&mut renderer, &mut stores, viewport, corner, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, corner, &draws));
    let frame = frame_pixels(&mut renderer);
    let most = (frame.as_chunks::<4>().0.iter())
        .map(|pixel| pixel[0])
        .max()
        .expect("a pixel");
    // Level 64 is a twentieth of white. The line was a quarter of it, over 500 pixels.
    assert!(
        most <= 64,
        "the sun shows by level {most} through thin walls"
    );
    // The whole wall, a unit from it, whose middle is the view's.
    let whole = toward_the_wall(0.5, 0.5, 0.0);
    render_without_ui(&mut renderer, stores.data(viewport, whole, &draws));
    let frame = frame_pixels(&mut renderer);
    let half = 0.5 * SIZE as f32;
    let at = |x: f32, y: f32| {
        let across = half / math::libm::tanf(PI / 6.0);
        pixel_at(
            &frame,
            SIZE,
            [
                (half + (0.5 - x) * across) as u32,
                (half + (0.5 - y) * across) as u32,
            ],
        )
    };
    assert!(
        at(0.7, 0.2)[0] > 100,
        "the sun's patch is {:?}",
        at(0.7, 0.2)
    );
    assert_eq!(at(0.7, 0.6), [0, 0, 0, 255], "under the ceiling");
    shut_down(renderer);
}

/// A multi-level sphere whose shadow map's texels are finer than the view's pixels casts no
/// shadows on itself: neither after a lower render scale drops the view to a coarser level while a
/// kept map holds the finer one, nor after the view backs away across the level's boundary under a
/// still sun.
pub(crate) fn multi_lod_spheres_cast_no_shadows_on_themselves() {
    const SIZE: u32 = 320;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // Level 0 is 32 by 36; level 1 takes every second ring and segment, whose chords dip ~6 mm
    // inside level 0's sphere (radius 0.5). At 320 px and z = 5.5 (near 6 m), allowed is ~17 mm
    // (level 0); at z = 8.0 (near 8.5 m), ~25 mm (level 1); at half render scale (160 px, z = 5.5),
    // ~35 mm (level 1). Cascade 1's texels at VeryHigh (4096) are ~3 mm.
    let (vertices, mut indices) = sphere_of(0.5, 32, 36);
    let finest = indices.len() as u32;
    let across = 37;
    for ring in (0..32).step_by(2) {
        for segment in (0..36).step_by(2) {
            let at = ring * across + segment;
            let (below, next) = (at + 2 * across, at + 2);
            indices.extend_from_slice(&[at, below, next, next, below, below + 2]);
        }
    }
    let coarse = indices.len() as u32 - finest;
    let levels = vec![
        Lod {
            start: 0,
            count: finest,
            error: 0.0,
        },
        Lod {
            start: finest,
            count: coarse,
            error: 0.022,
        },
    ];
    let mut ball = ModelMesh::pack("ball", &vertices, indices, levels).expect("a mesh");
    if CUT_MESHLETS.load(Ordering::Relaxed) {
        cut_meshlets(&mut ball);
    }
    let ball = stores.meshes.add_model("ball", &ball).expect("a mesh");
    let blue = Material {
        base_color: Vec4::new(0.08, 0.35, 0.75, 1.0),
        workflow: metallic(0.0, 0.8),
        ..Material::default()
    };
    let material = stores.materials.add(&blue);
    let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
    // One sphere in the kept scene, one in the frame's draws, side by side at z = -1.
    stores.scene.set(
        0,
        Mat4::from_translation(Vec3::new(-0.9, 0.5, -1.0)),
        &draw,
        1,
    );
    let mut draws = Draws::default();
    draws.draw_scene();
    draws.push_draw(Mat4::from_translation(Vec3::new(0.9, 0.5, -1.0)), &draw, 2);
    let looking_from = |z: f64| Viewpoint {
        position: DVec3::new(0.0, 1.7, z),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: 0.872_664_63,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    let direction = Vec3::new(0.4, -0.6, -0.7);
    let check_clean = |renderer: &mut Renderer,
                       stores: &mut Stores,
                       viewpoint: Viewpoint,
                       render_scale: f32,
                       what: &str| {
        let shadowed = frame_pixels(renderer);
        stores.lights = vec![sun(direction, None)];
        for _ in 0..2 {
            let data = RenderData {
                render_scale,
                shadow_quality: ShadowQuality::VeryHigh,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        let lit = frame_pixels(renderer);
        let differ = (lit.as_chunks::<4>().0.iter())
            .zip(shadowed.as_chunks::<4>().0)
            .filter(|(a, b)| a.iter().zip(*b).any(|(&a, &b)| a.abs_diff(b) > 2))
            .count();
        assert_eq!(
            differ, 0,
            "{what}: {differ} pixels on the spheres shadowed themselves"
        );
    };
    // Settle the scene's sphere so both sit in the kept still shadow maps at z = 5.5 (level 0).
    let near = looking_from(5.5);
    stores.lights = vec![sun(direction, Some(60.0))];
    settle(&mut renderer, &mut stores, viewport, near, &draws);
    for _ in 0..STILL_AFTER + 3 {
        let data = RenderData {
            shadow_quality: ShadowQuality::VeryHigh,
            ..stores.data(viewport, near, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Held; 5]);
    // Back away smoothly under a still sun across the level 0 -> 1 boundary (z ~ 7.05) inside
    // Cascade 1, keeping the maps without drawing any afresh.
    for step in 1..=10 {
        let viewpoint = looking_from(5.5 + f64::from(step) * 0.25);
        let data = RenderData {
            shadow_quality: ShadowQuality::VeryHigh,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let drawn = shadows_drawn(&renderer);
        assert!(
            drawn.iter().all(|d| *d != ShadowDrawn::Afresh),
            "retreat step {step} drew a map afresh: {drawn:?}"
        );
    }
    check_clean(
        &mut renderer,
        &mut stores,
        looking_from(8.0),
        1.0,
        "after backing away",
    );
    // Warm the kept maps at full scale (level 0), then drop to half scale (level 1).
    stores.lights = vec![sun(direction, Some(60.0))];
    for _ in 0..3 {
        let data = RenderData {
            shadow_quality: ShadowQuality::VeryHigh,
            ..stores.data(viewport, near, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Held; 5]);
    for frame in 0..2 {
        let data = RenderData {
            render_scale: 0.5,
            shadow_quality: ShadowQuality::VeryHigh,
            ..stores.data(viewport, near, &draws)
        };
        render_without_ui(&mut renderer, data);
        let drawn = shadows_drawn(&renderer);
        if frame == 0 {
            assert!(
                drawn.iter().any(|d| matches!(d, ShadowDrawn::Part(1..)))
                    && drawn
                        .iter()
                        .all(|d| matches!(d, ShadowDrawn::Held | ShadowDrawn::Part(_))),
                "halving render scale should redraw only the spheres' tiles: {drawn:?}"
            );
        } else {
            assert_eq!(drawn, [ShadowDrawn::Held; 5]);
        }
    }
    check_clean(
        &mut renderer,
        &mut stores,
        near,
        0.5,
        "after halving render scale",
    );
    shut_down(renderer);
}

/// [`model_square`] with vertex alpha from opaque at its left edge to transparent at its right.
///
/// Masked, it draws its left half.
fn half_square(meshes: &mut Meshes) -> Mesh<PackedVertex> {
    let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
        position: Vec3::new(x, y, 0.0),
        uv: Vec2::from(uv),
        color: Vec4::new(1.0, 1.0, 1.0, 0.5 - x),
        normal: Vec3::Z,
        tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
    };
    let corners = [
        corner([-0.5, -0.5], [0.0, 1.0]),
        corner([0.5, -0.5], [1.0, 1.0]),
        corner([0.5, 0.5], [1.0, 0.0]),
        corner([-0.5, 0.5], [0.0, 0.0]),
    ];
    add_model(meshes, "half square", &corners, &[0, 1, 2, 2, 3, 0])
}

/// Meshlets of two-level spheres draw as by indices, through mesh or vertex shaders.
///
/// The spheres are opaque and masked, mirrored, stretched (which their cones don't turn with) and
/// partly outside. Each channel is within 1 of drawing by indices, with fewer triangles counted.
/// The frames match their reference, via the visibility buffer too. Lavapipe's mesh shaders round
/// a few pixels otherwise, where the normal's change widens roughness.
pub(crate) fn meshlets_draw_as_their_indices_do(mesh_shaders: bool) {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 128;
    let render = |meshlets: bool, visibility_buffer: bool| {
        let settings = Settings {
            mesh_shaders: Some(mesh_shaders),
            visibility_buffer,
            ..settings(None)
        };
        let mut renderer =
            match Renderer::headless_on(&harness::instance(), &settings, WIDTH, HEIGHT) {
                Ok(renderer) => renderer,
                Err(error) => {
                    assert_eq!(
                        error.code(),
                        gg_gpu::codes::GPU_NO_MESH_SHADERS,
                        "{error:#}"
                    );
                    harness::skip(error);
                    return None;
                }
            };
        let mut stores = Stores::default();
        let floor = model_square(&mut stores.meshes);
        // Its finest level, then every other ring and segment of it.
        let (vertices, mut indices) = sphere_of(1.0, 24, 48);
        let finest = indices.len() as u32;
        let across = 49;
        for ring in (0..24).step_by(2) {
            for segment in (0..48).step_by(2) {
                let at = ring * across + segment;
                let (below, next) = (at + 2 * across, at + 2);
                indices.extend_from_slice(&[at, below, next, next, below, below + 2]);
            }
        }
        let coarse = indices.len() as u32 - finest;
        let levels = vec![
            Lod {
                start: 0,
                count: finest,
                error: 0.0,
            },
            Lod {
                start: finest,
                count: coarse,
                error: 0.03,
            },
        ];
        let mut ball = ModelMesh::pack("ball", &vertices, indices, levels).expect("a mesh");
        if meshlets {
            cut_meshlets(&mut ball);
        }
        let ball = stores.meshes.add_model("ball", &ball).expect("a mesh");
        let add = |stores: &mut Stores, mesh, material: Material| {
            let material = stores.materials.add(&material);
            MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
        };
        let gray = Material {
            base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
            workflow: metallic(0.0, 0.8),
            ..Material::default()
        };
        let blue = Material {
            base_color: Vec4::new(0.2, 0.4, 0.9, 1.0),
            workflow: metallic(0.0, 0.3),
            ..gray
        };
        let masked = Material {
            base_color: Vec4::new(0.9, 0.4, 0.1, 1.0),
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            ..blue
        };
        let floor = add(&mut stores, floor, gray);
        let opaque = add(&mut stores, ball, blue);
        let masked = add(&mut stores, ball, masked);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 1);
        let placed = [
            (Vec3::ONE, Vec3::new(0.0, 1.0, 0.0), &opaque),
            (Vec3::ONE, Vec3::new(2.4, 1.0, -1.0), &masked),
            (
                Vec3::new(-1.0, 1.0, 1.0),
                Vec3::new(-2.2, 1.0, 1.0),
                &opaque,
            ),
            (Vec3::new(1.0, 0.5, 1.0), Vec3::new(3.0, 0.5, 2.0), &masked),
            (Vec3::ONE, Vec3::new(-6.0, 1.0, -1.0), &opaque),
            (Vec3::ONE, Vec3::new(-3.0, 1.0, -14.0), &masked),
        ];
        for (i, &(scale, at, draw)) in placed.iter().enumerate() {
            let transform = Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, at);
            draws.push_draw(transform, draw, 2 + i as u64);
        }
        stores.lights = vec![RenderLight {
            color: Vec3::splat(4.0),
            ..sun(Vec3::new(0.9, -0.8, 0.7), Some(30.0))
        }];
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 3.0, 7.0),
            rotation: Quat::from_rotation_x(-0.35),
            projection: Projection::Perspective {
                fov: PI / 4.0,
                near: 0.1,
            },
        };
        let viewport = filling([WIDTH, HEIGHT]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        // Past the frame the mesh became drawable in. That frame drew it by its indices, with no
        // room planned for its meshlets.
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let counts = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        Some((counts, pixels))
    };
    let Some((by_indices, indexed)) = render(false, false) else {
        return;
    };
    let (by_meshlets, cut) = render(true, false).expect("mesh shaders already verified");
    for at in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| [x, y])) {
        let (got, was) = (pixel_at(&cut, WIDTH, at), pixel_at(&indexed, WIDTH, at));
        assert!(
            close(got, was),
            "meshlets draw {at:?} as {got:?}, indices as {was:?}"
        );
    }
    assert_eq!(
        (by_meshlets.draws, by_meshlets.instances),
        (by_indices.draws, by_indices.instances),
        "the same instances at the same levels"
    );
    assert!(
        by_meshlets.triangles > 0 && by_meshlets.triangles < by_indices.triangles,
        "{by_meshlets:?} against {by_indices:?}"
    );
    compare("meshlets", WIDTH, HEIGHT, &cut);
    let (seen_counts, seen) = render(true, true).expect("mesh shaders already verified");
    assert_eq!(seen_counts, by_meshlets, "the same draws");
    compare("meshlets", WIDTH, HEIGHT, &seen);

    // Double-sided opaque and masked meshlets beside a 200-instance (4-block) small-meshlet batch,
    // exercising multi-block `offsets_main` scan and multi-instance `meshlets_main` packing, with
    // two workgroups sharing each full block's meshlets.
    let render_batch = |meshlets: bool, visibility_buffer: bool| {
        let settings = Settings {
            mesh_shaders: Some(mesh_shaders),
            visibility_buffer,
            ..settings(None)
        };
        let mut renderer = Renderer::headless_on(&harness::instance(), &settings, WIDTH, HEIGHT)
            .expect("mesh shaders already verified");
        let mut stores = Stores::default();
        // Small 4-meshlet sphere (187 vertices, 320 triangles).
        let (verts, idx) = sphere_of(0.18, 10, 16);
        let mut small = ModelMesh::pack("small ball", &verts, idx, Vec::new()).expect("a mesh");
        if meshlets {
            cut_meshlets(&mut small);
            assert_eq!(small.meshlets.meshlets.len(), 4);
        }
        let small = stores
            .meshes
            .add_model("small ball", &small)
            .expect("a mesh");
        // 1-meshlet plate with left-to-right vertex alpha ramp for double-sided opaque & masked.
        let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
            position: Vec3::new(x, y, 0.0),
            uv: Vec2::from(uv),
            color: Vec4::new(1.0, 1.0, 1.0, 0.5 - x),
            normal: Vec3::Z,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        };
        let plate_verts = [
            corner([-0.5, -0.5], [0.0, 1.0]),
            corner([0.5, -0.5], [1.0, 1.0]),
            corner([0.5, 0.5], [1.0, 0.0]),
            corner([-0.5, 0.5], [0.0, 0.0]),
        ];
        let mut plate_mesh = ModelMesh::pack(
            "double plate",
            &plate_verts,
            vec![0, 1, 2, 2, 3, 0],
            Vec::new(),
        )
        .expect("a mesh");
        if meshlets {
            cut_meshlets(&mut plate_mesh);
            assert_eq!(plate_mesh.meshlets.meshlets.len(), 1);
        }
        let plate = stores
            .meshes
            .add_model("double plate", &plate_mesh)
            .expect("a mesh");
        let add = |stores: &mut Stores, mesh, material: Material| {
            let material = stores.materials.add(&material);
            MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
        };
        let batch_mat = Material {
            base_color: Vec4::new(0.25, 0.65, 0.85, 1.0),
            workflow: metallic(0.0, 0.4),
            ..Material::default()
        };
        let double_opaque_mat = Material {
            base_color: Vec4::new(0.85, 0.75, 0.2, 1.0),
            workflow: metallic(0.0, 0.5),
            double_sided: true,
            ..Material::default()
        };
        let double_masked_mat = Material {
            base_color: Vec4::new(0.9, 0.25, 0.35, 1.0),
            workflow: metallic(0.0, 0.5),
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            double_sided: true,
            ..Material::default()
        };
        let batch_draw = add(&mut stores, small, batch_mat);
        let double_opaque = add(&mut stores, plate, double_opaque_mat);
        let double_masked = add(&mut stores, plate, double_masked_mat);
        let mut draws = Draws::default();
        // 200 instances across 4 blocks (64 + 64 + 64 + 8), with outer columns frustum-culled
        // so `gs_prefix` mixes culled and surviving instances across every block.
        for i in 0..200u32 {
            let col = (i % 20) as f32 - 9.5;
            let row = (i / 20) as f32 - 4.5;
            let at = Vec3::new(col * 0.55, row * 0.45, -2.5 - (i % 5) as f32 * 0.3);
            let transform = Mat4::from_translation(at);
            draws.push_draw(transform, &batch_draw, 10 + u64::from(i));
        }
        // Front-facing and back-facing (rotated PI around Y) double-sided opaque & masked plates.
        let plates = [
            (Vec3::new(-1.6, 0.9, -0.5), 0.2_f32, &double_opaque),
            (Vec3::new(-0.5, 0.9, -0.5), PI - 0.2, &double_opaque),
            (Vec3::new(0.6, 0.9, -0.5), 0.2_f32, &double_masked),
            (Vec3::new(1.7, 0.9, -0.5), PI - 0.2, &double_masked),
        ];
        for (i, &(at, yaw, draw)) in plates.iter().enumerate() {
            let transform = Mat4::from_rotation_translation(Quat::from_rotation_y(yaw), at);
            draws.push_draw(transform, draw, 300 + i as u64);
        }
        stores.lights = vec![RenderLight {
            color: Vec3::splat(3.5),
            ..sun(Vec3::new(0.5, -0.7, -0.5), None)
        }];
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 0.0, 3.5),
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: PI / 4.0,
                near: 0.1,
            },
        };
        let viewport = filling([WIDTH, HEIGHT]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let counts = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        (counts, pixels)
    };
    let (batch_idx_counts, batch_indexed) = render_batch(false, false);
    let (batch_fwd_counts, batch_fwd) = render_batch(true, false);
    let (batch_vis_counts, batch_vis) = render_batch(true, true);
    assert!(
        batch_idx_counts.instances >= 100,
        "expected multi-block surviving instances, got {:?}",
        batch_idx_counts
    );
    assert_eq!(
        (batch_fwd_counts.draws, batch_fwd_counts.instances),
        (batch_idx_counts.draws, batch_idx_counts.instances),
        "multi-block batch keeps the same instances"
    );
    assert!(
        batch_fwd_counts.triangles > 0 && batch_fwd_counts.triangles < batch_idx_counts.triangles,
        "cone culling drops back-facing meshlets: {batch_fwd_counts:?} vs {batch_idx_counts:?}"
    );
    assert_eq!(
        batch_vis_counts, batch_fwd_counts,
        "visibility buffer matches forward meshlet counts"
    );
    for at in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| [x, y])) {
        let (got, was) = (
            pixel_at(&batch_fwd, WIDTH, at),
            pixel_at(&batch_indexed, WIDTH, at),
        );
        assert!(
            close(got, was),
            "multi-block forward meshlets draw {at:?} as {got:?}, indices as {was:?}"
        );
    }
    // Visibility shading computes per-pixel analytic normal derivatives rather than 2x2 quad
    // `ddx`/`ddy`, so specular roughness filtering on small spheres can differ by a few levels.
    let (vis_apart, vis_most) = (
        pixels_apart(&batch_vis, &batch_indexed),
        apart(&batch_vis, &batch_indexed),
    );
    assert!(
        vis_apart <= 8 && vis_most <= 8,
        "multi-block visibility meshlets differ on {vis_apart} pixels by up to {vis_most} levels"
    );
}

/// Shadowed models against their reference.
///
/// A sphere, a post and a plate masked to its left half are shadowed toward the view. A dim
/// unshadowed front light shows the shade. The sphere shades its own far side.
pub(crate) fn shadowed_models_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let half = half_square(&mut stores.meshes);
    let sphere = sphere(&mut stores.meshes, 0.6, 24, 48);
    let add = |stores: &mut Stores, mesh, material: Material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
    };
    let gray = Material {
        base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
        workflow: metallic(0.0, 0.8),
        ..Material::default()
    };
    let orange = Material {
        base_color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        workflow: metallic(0.0, 0.5),
        ..gray
    };
    let blue = Material {
        base_color: Vec4::new(0.2, 0.4, 0.9, 1.0),
        workflow: metallic(0.0, 0.3),
        ..gray
    };
    let cut = Material {
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        double_sided: true,
        ..orange
    };
    let floor = add(&mut stores, square, gray);
    let ball = add(&mut stores, sphere, blue);
    let post = add(&mut stores, square, orange);
    let plate = add(&mut stores, half, cut);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(Mat4::from_translation(Vec3::new(0.1, 0.6, 0.2)), &ball, 0);
    // A post 0.4 across and 1.6 tall, of four squares facing out.
    for turn in 0..4 {
        let rotation = Quat::from_rotation_y(turn as f32 * FRAC_PI_2);
        let out = rotation * Vec3::new(0.0, 0.0, 0.2);
        let face = Mat4::from_scale_rotation_translation(
            Vec3::new(0.4, 1.6, 1.0),
            rotation,
            Vec3::new(1.5, 0.8, -1.0) + out,
        );
        draws.push_draw(face, &post, 0);
    }
    let upright = Mat4::from_scale_rotation_translation(
        Vec3::new(1.2, 1.0, 1.0),
        Quat::from_rotation_y(0.3),
        Vec3::new(-1.5, 0.5, -0.9),
    );
    draws.push_draw(upright, &plate, 0);
    // The dim front light, then the shadowing one.
    stores.lights = vec![
        RenderLight {
            color: Vec3::splat(0.6),
            ..sun(Vec3::new(-0.3, -0.6, -1.0), None)
        },
        RenderLight {
            color: Vec3::splat(4.0),
            ..sun(Vec3::new(0.9, -0.8, 0.7), Some(20.0))
        },
    ];
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.6, 4.2),
        rotation: Quat::from_rotation_x(-0.5),
        projection: Projection::Perspective {
            fov: PI / 4.0,
            near: 0.1,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    check(renderer, "shadowed_models", WIDTH, HEIGHT);
}

/// A large 1-meshlet quad (`> 8192` px/triangle) routes to forward rasterization beside a dense
/// multi-meshlet sphere in the visibility buffer, sharing `"view depth"` / `"view normals"` with no
/// separate `"opaque depth"` / `"opaque normals"` / `"opaque motion"` targets and matching forward
/// rendering.
pub(crate) fn large_triangle_quad_routes_forward_beside_dense_meshlet_sphere() {
    const SIZE: u32 = 192;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 4.0),
        rotation: Quat::from_rotation_x(-0.42),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let render_scene = |visibility_buffer: bool| {
        let cfg = Settings {
            visibility_buffer,
            ..settings(None)
        };
        let mut renderer =
            Renderer::headless_on(&harness::instance(), &cfg, SIZE, SIZE).expect("a renderer");
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.3; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            color: Vec3::splat(3.0),
            ..sun(Vec3::new(0.8, -1.0, -0.5), Some(20.0))
        }];
        stores.ambient_occlusion = Some(AmbientOcclusion::default());
        stores.reflections = Some(Reflections::default());

        // 1-meshlet quad: scaled 20x20, ~277k px/triangle >> 8192 -> routes forward.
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
        let mut quad_mesh =
            ModelMesh::pack("large quad", &corners, vec![0, 1, 2, 2, 3, 0], Vec::new())
                .expect("quad");
        cut_meshlets(&mut quad_mesh);
        assert_eq!(quad_mesh.meshlets.levels[0][1], 1);
        let quad = stores
            .meshes
            .add_model("large quad", &quad_mesh)
            .expect("quad mesh");

        // Dense sphere: 4096 triangles (> 32 meshlets) -> stays in the visibility buffer.
        let (verts, indices) = sphere_of(0.8, 32, 64);
        let mut ball_mesh =
            ModelMesh::pack("dense sphere", &verts, indices, Vec::new()).expect("sphere");
        cut_meshlets(&mut ball_mesh);
        assert!(ball_mesh.meshlets.levels[0][1] > 8);
        let ball = stores
            .meshes
            .add_model("dense sphere", &ball_mesh)
            .expect("sphere mesh");

        let floor_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.75, 0.75, 0.75, 1.0),
            workflow: metallic(0.0, 0.25),
            ..Material::default()
        });
        let ball_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.2, 0.45, 0.9, 1.0),
            workflow: metallic(0.0, 0.3),
            ..Material::default()
        });
        let floor =
            MeshDraw::with_material(quad, floor_mat, &stores.materials, &mut stores.shaders);
        let sphere =
            MeshDraw::with_material(ball, ball_mat, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 0.85, 0.0)),
            &sphere,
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
        let images: Vec<String> = renderer
            .images()
            .iter()
            .map(|image| image.name.to_owned())
            .collect();
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        (images, pixels)
    };

    let (vis_images, vis_pixels) = render_scene(true);
    let has = |name: &str| vis_images.iter().any(|img| img == name);
    assert!(
        has("view visibility"),
        "dense sphere uses visibility buffer"
    );
    assert!(has("view depth"));
    assert!(has("view normals"));
    assert!(
        !has("opaque depth"),
        "routed-forward model quad shares view depth: {vis_images:?}"
    );
    assert!(
        !has("opaque normals"),
        "routed-forward model quad shares view normals: {vis_images:?}"
    );
    assert!(
        !has("opaque motion"),
        "routed-forward model quad shares view motion: {vis_images:?}"
    );

    let (_, fwd_pixels) = render_scene(false);
    let diff = linear_distance(&vis_pixels, &fwd_pixels);
    assert!(
        diff < 0.02,
        "visibility + large-triangle forward routing diverged from forward: {diff:.4}"
    );
    let center = pixel_at(&vis_pixels, SIZE, [SIZE / 2, SIZE / 2]);
    assert!(
        !close(center, CLEARED),
        "sphere should be drawn: {center:?}"
    );
}
