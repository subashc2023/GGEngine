//! GPU tests for BRDF lighting, spheres, skies, shading view modes, shader antialiasing, and atmospheres.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::FRAC_PI_4;
use std::f32::consts::PI;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_renderer::{
    AlphaMode, AmbientOcclusion, Antialiasing, Atmosphere, Births, Bursts, Channel, Circle, Draws,
    Emission, EmitterShape, Fog, FrameImage, Glyph, ImageKind, Lens, Map, Material, MeshDraw,
    Mipmaps, Particles, Projection, RenderData, RenderLight, RenderLightKind, Renderer, Sampled,
    SkyImage, Sprite, Texels, Texture, Textures, Tonemapper, ViewMode, Viewpoint, Volume, Workflow,
};

use crate::path_tracing::{Ground, traced_reflected};
use crate::support::*;

/// Lights shade model squares lit head-on by the BRDF paths traced take ([`traced_reflected`]),
/// checked at each middle.
///
/// Under `E` = π lux and roughness 1, GGX's lobe is 1/π and its visibility 1/(4 cos). The squares
/// cover unlit, emission, normal and metallic-roughness maps in each format, and maps never filled.
/// The last is specular-glossiness gray of specular 0.2 and diffuse 0.5: it diffuses 0.5 times
/// 0.8, less Fresnel's 0.2 head-on, and reflects 0.2 / 4.
///
/// - A point of 4π candela 2 above lights the first square as the sun did.
/// - With a range, the point does so by KHR_lights_punctual's window.
/// - A spot lights it alike inside its inner cone, and not at all outside its outer.
pub(crate) fn lights_shade_as_the_brdf_defines() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 11;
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
    let square = model_square(&mut stores.meshes);
    // A level of 4 by 4 texels, X tilted toward +X by 60°, as a normal map holds it.
    let tilted: [u8; 4] = [238, 128, 255, 255];
    let textures = &mut stores.textures;
    let mut map = |name, texel: [u8; 4], map| {
        let pixels = [texel; 16];
        let added = textures.add(name, [4, 4], pixels.as_flattened(), Texels::Map(map));
        Sampled::of(added.expect("a map"))
    };
    let normals = map("normals", tilted, Map::Normal);
    let dielectric_surface = map("surface", [0, 255, 0, 255], Map::MetallicRoughness);
    // BC5's two channels, each a block of its endpoints and every index 0.
    let mut bc5 = [0; 16];
    bc5[..2].fill(tilted[0]);
    bc5[8..10].fill(tilted[1]);
    let normal_map = Texels::CompressedMap {
        map: Map::Normal,
        bc5: true,
        mipmapped: false,
    };
    let compressed_normals = textures.add("bc5 normals", [4, 4], &bc5[..], normal_map);
    let compressed_normals = Sampled::of(compressed_normals.expect("a BC5 map"));
    // Nearly `tilted`, because BC7's mode 6 holds only odd channels exactly. The shader ignores Z.
    let bc7_tilted: [u8; 4] = [239, 129, 255, 255];
    let bc7_normal_map = Texels::CompressedMap {
        map: Map::Normal,
        bc5: false,
        mipmapped: false,
    };
    let block = bc7_block(bc7_tilted);
    let bc7_normals = textures.add("bc7 normals", [4, 4], &block[..], bc7_normal_map);
    let bc7_normals = Sampled::of(bc7_normals.expect("a BC7 normal map"));
    // And metallic 1/255.
    let surface_map = Texels::CompressedMap {
        map: Map::MetallicRoughness,
        bc5: false,
        mipmapped: false,
    };
    let block = bc7_block([1, 255, 1, 255]);
    let compressed_surface = textures.add("bc7 surface", [4, 4], &block[..], surface_map);
    let compressed_surface = Sampled::of(compressed_surface.expect("a BC7 map"));
    let reserve = |textures: &mut Textures, name, map| {
        let reserved = textures.reserve(name, [4, 4], Texels::Map(map));
        Sampled::of(reserved.expect("a slot"))
    };
    let unfilled_normals = reserve(textures, "unfilled normals", Map::Normal);
    let unfilled_surface = reserve(textures, "unfilled surface", Map::MetallicRoughness);
    let gray = Material {
        base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let metal = Material {
        workflow: metallic(1.0, 1.0),
        ..gray
    };
    let materials = [
        gray,
        Material {
            unlit: true,
            ..gray
        },
        Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            emissive: Vec3::splat(0.25),
            ..metal
        },
        Material {
            normal_texture: Some(normals),
            ..gray
        },
        Material {
            normal_texture: Some(compressed_normals),
            ..gray
        },
        Material {
            normal_texture: Some(unfilled_normals),
            ..gray
        },
        Material {
            metallic_roughness_texture: dielectric_surface,
            ..metal
        },
        Material {
            metallic_roughness_texture: compressed_surface,
            ..metal
        },
        Material {
            metallic_roughness_texture: unfilled_surface,
            ..metal
        },
        Material {
            normal_texture: Some(bc7_normals),
            ..gray
        },
        Material {
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::splat(0.2),
                glossiness: 0.0,
            },
            ..gray
        },
    ];
    let at = |i: u32| Vec3::new(i as f32 - (SQUARES - 1) as f32 / 2.0, 0.0, 0.0);
    let mut draws = Draws::default();
    for (i, material) in (0..).zip(&materials) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(at(i)), &draw, 0);
    }
    let pi = Vec3::splat(PI);
    let sun = RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: pi,
        range: None,
        shadow_distance: None,
        size: 0.0,
    };
    stores.lights = vec![sun];
    let viewport = filling([WIDTH, SIDE]);
    // The unfilled maps' textures never stream, so frames are rendered until the rest have.
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    // What `ground` shows where its normal is `cos` from the view's way and the light's, both +Z.
    let shaded = |ground: Ground, cos: f32| {
        let cos = f64::from(cos);
        let n = DVec3::new((1.0 - cos * cos).sqrt(), 0.0, cos);
        (traced_reflected(ground, n, DVec3::Z, DVec3::Z).x * std::f64::consts::PI) as f32
    };
    let gray_ground = Ground {
        base: Vec3::splat(0.5),
        metallic: 0.0,
        roughness: 1.0,
        specular: 1.0,
    };
    let lit = |cos: f32| shaded(gray_ground, cos);
    // A tilted normal as the shader makes it from the map's X and Y.
    let cos_of = |tilted: [u8; 4]| {
        let [x, y] = [tilted[0], tilted[1]].map(|byte| f32::from(byte) / 255.0 * 2.0 - 1.0);
        let z = (1.0 - x * x - y * y).sqrt();
        z / (x * x + y * y + z * z).sqrt()
    };
    let tilted_cos = cos_of(tilted);
    let flat = {
        let flat = 128.0_f32 / 255.0 * 2.0 - 1.0;
        let z = (1.0 - 2.0 * flat * flat).sqrt();
        z / (2.0 * flat * flat + z * z).sqrt()
    };
    let barely_metallic = Ground {
        metallic: 1.0 / 255.0,
        ..gray_ground
    };
    let metal_ground = Ground {
        metallic: 1.0,
        ..gray_ground
    };
    let expected = [
        lit(1.0),
        0.5,
        0.25,
        lit(tilted_cos),
        lit(tilted_cos),
        lit(flat),
        lit(1.0),
        shaded(barely_metallic, 1.0),
        shaded(metal_ground, 1.0),
        lit(cos_of(bc7_tilted)),
        0.5 * 0.8 * 0.8 + 0.2 / 4.0,
    ];
    let shown = |renderer: &mut Renderer, i: u32| {
        let frame = frame_pixels(renderer);
        pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2])
    };
    let gray_of = |value: f32| {
        let byte = encoded(value);
        [byte, byte, byte, 255]
    };
    for (i, value) in (0..).zip(expected) {
        let got = shown(&mut renderer, i);
        assert!(
            close(got, gray_of(value)),
            "square {i} shows {got:?}, not {value} encoded, {:?}",
            gray_of(value)
        );
    }
    let over_first = at(0) + Vec3::new(0.0, 0.0, 2.0);
    let point = RenderLight {
        kind: RenderLightKind::Point,
        position: over_first,
        color: Vec3::splat(4.0 * PI),
        ..sun
    };
    let reach2 = (2.0_f32 / 2.5) * (2.0 / 2.5);
    let window = 1.0 - reach2 * reach2;
    let spot = RenderLight {
        kind: RenderLightKind::Spot {
            inner: 0.1,
            outer: 0.2,
        },
        ..point
    };
    let cases = [
        (point, [(0, lit(1.0))]),
        (
            RenderLight {
                range: Some(2.5),
                ..point
            },
            [(0, lit(1.0) * window)],
        ),
        (spot, [(0, lit(1.0))]),
    ];
    for (light, checks) in cases {
        stores.lights = vec![light];
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        for (i, value) in checks {
            let got = shown(&mut renderer, i);
            assert!(
                close(got, gray_of(value)),
                "{light:?}: square {i} shows {got:?}, not {value} encoded"
            );
        }
    }
    // Outside the spot's outer cone, the dielectric of the metallic-roughness map shows nothing.
    assert!(close(shown(&mut renderer, 6), [0, 0, 0, 255]));
    shut_down(renderer);
}

/// Back faces flip their normal maps, on squares lit from above and in front.
///
/// A back face whose map tilts toward +Y shows like a front tilted toward -Y. glTF flips a back
/// face's whole tangent space, bitangent too. A front mirrored across X winds the other way, yet
/// shows like the unmirrored one, double-sided or not.
pub(crate) fn back_faces_flip_their_normal_maps() {
    const SIDE: u32 = 16;
    const WIDTH: u32 = 5 * SIDE;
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
    let square = model_square(&mut stores.meshes);
    // Levels of 4 by 4 texels, Y of -127/255 and 127/255, as a normal map holds them: about 30°.
    let mut map = |name, y: u8| {
        let pixels = [[128, y, 255, 255]; 16];
        let texels = Texels::Map(Map::Normal);
        let added = stores
            .textures
            .add(name, [4, 4], pixels.as_flattened(), texels);
        Sampled::of(added.expect("a map"))
    };
    let (down, up) = (map("tilted down", 64), map("tilted up", 191));
    let at = |i: f32| Mat4::from_translation(Vec3::new(i - 2.0, 0.0, 0.0));
    let mirrored = Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    let squares = [
        (down, true, at(0.0)),
        (up, true, at(1.0) * Mat4::from_rotation_y(PI)),
        (up, true, at(2.0)),
        (down, true, at(3.0) * mirrored),
        (down, false, at(4.0) * mirrored),
    ];
    let mut draws = Draws::default();
    for (normals, double_sided, transform) in squares {
        let material = stores.materials.add(&Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, 1.0),
            double_sided,
            normal_texture: Some(normals),
            ..Material::default()
        });
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(transform, &draw, 0);
    }
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(0.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(PI),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let viewport = filling([WIDTH, SIDE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Renders past the frame the mesh became drawable in, because that frame drew it by its
    // indices.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    let [down, back, up, mirrored, mirrored_one_side] =
        [0, 1, 2, 3, 4].map(|i| pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]));
    assert!(
        close(back, down),
        "the back shows {back:?}, not {down:?}, as the front tilted down does"
    );
    assert!(
        !close(back, up),
        "the back shows {back:?}, as the front tilted up does"
    );
    for (sided, shown) in [("double", mirrored), ("single", mirrored_one_side)] {
        assert!(
            close(shown, down),
            "the {sided}-sided front mirrored shows {shown:?}, not {down:?}, as it does unmirrored"
        );
    }
    shut_down(renderer);
}

/// Lit spheres of one color match their reference.
///
/// The spheres are opaque, rough 0 to 1 left to right and metallic 0 to 1 top to bottom. They are
/// lit from the upper left front, seen in perspective, through PBR Neutral.
pub(crate) fn lit_spheres_match_their_reference() {
    const SIZE: u32 = 200;
    const STEPS: u32 = 5;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 9.0),
        projection: Projection::Perspective {
            fov: PI / 6.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let sphere = sphere(&mut stores.meshes, 0.42, 24, 48);
    let mut draws = Draws::default();
    let step = |i: u32| i as f32 / (STEPS - 1) as f32;
    for row in 0..STEPS {
        for column in 0..STEPS {
            let material = Material {
                base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
                workflow: metallic(step(row), step(column)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
            let middle = (STEPS - 1) as f32 / 2.0;
            let at = Vec3::new(column as f32 - middle, middle - row as f32, 0.0);
            draws.push_draw(Mat4::from_translation(at), &draw, 0);
        }
    }
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(1.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(4.0),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    check(renderer, "lit_spheres", SIZE, SIZE);
}

/// A floor and spheres under many lights match their references.
///
/// The lights are 81 points in a grid past the views' edges (some shine in from outside), four
/// spots, a far point without a range and a shadowing sun. The scene is drawn in perspective and
/// orthographically. The references are drawn with every light shading every fragment.
pub(crate) fn many_lights_match_their_reference() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 144;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.6, 16, 32);
    let floor = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let shiny = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        workflow: metallic(0.0, 0.4),
        ..Material::default()
    };
    let mut draws = Draws::default();
    let floor = stores.materials.add(&floor);
    let floor = MeshDraw::with_material(square, floor, &stores.materials, &mut stores.shaders);
    draws.push_draw(facing_up(24.0, Vec3::ZERO), &floor, 0);
    let shiny = stores.materials.add(&shiny);
    let ball = MeshDraw::with_material(ball, shiny, &stores.materials, &mut stores.shaders);
    for at in [
        [-2.5, -1.0],
        [0.0, 1.5],
        [2.5, -1.0],
        [-1.0, -3.5],
        [3.5, 2.5],
    ] {
        let at = Vec3::new(at[0], 0.6, at[1]);
        draws.push_draw(Mat4::from_translation(at), &ball, 0);
    }
    let colors = [
        Vec3::new(1.0, 0.2, 0.2),
        Vec3::new(0.2, 1.0, 0.2),
        Vec3::new(0.2, 0.3, 1.0),
        Vec3::new(1.0, 0.9, 0.2),
        Vec3::new(1.0, 0.2, 1.0),
        Vec3::new(0.2, 1.0, 1.0),
    ];
    let mut lights = Vec::new();
    for row in 0..9 {
        for column in 0..9 {
            let at = Vec3::new(column as f32 * 1.5 - 6.0, 0.8, row as f32 * 1.5 - 6.0);
            lights.push(RenderLight {
                kind: RenderLightKind::Point,
                position: at,
                direction: Vec3::NEG_Y,
                color: colors[(row * 9 + column) % colors.len()],
                range: Some(2.2),
                shadow_distance: None,
                size: 0.0,
            });
        }
        // The sun goes among them, not first, because a world's lights come in any order.
        if row == 4 {
            lights.push(sun(Vec3::new(0.4, -1.0, -0.3), Some(40.0)));
        }
    }
    for at in [[-3.0, -3.0], [3.0, -3.0], [-3.0, 3.0], [3.0, 3.0]] {
        lights.push(RenderLight {
            kind: RenderLightKind::Spot {
                inner: 0.3,
                outer: 0.5,
            },
            position: Vec3::new(at[0], 4.0, at[1]),
            direction: Vec3::NEG_Y,
            color: Vec3::splat(3.0),
            range: Some(7.0),
            shadow_distance: None,
            size: 0.0,
        });
    }
    lights.push(RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(0.0, 3.0, -9.0),
        direction: Vec3::NEG_Y,
        color: Vec3::new(2.0, 1.4, 0.8),
        range: None,
        shadow_distance: None,
        size: 0.0,
    });
    stores.lights = lights;
    let viewport = filling([WIDTH, HEIGHT]);
    let tilt = -math::libm::atan2f(7.0, 10.0);
    let perspective = Viewpoint {
        position: DVec3::new(0.0, 7.0, 10.0),
        rotation: Quat::from_rotation_x(tilt),
        projection: Projection::Perspective {
            fov: FRAC_PI_4,
            near: 0.5,
        },
    };
    settle(&mut renderer, &mut stores, viewport, perspective, &draws);
    compare("many_lights", WIDTH, HEIGHT, &frame_pixels(&mut renderer));
    let orthographic = looking_down(Vec3::new(0.0, 10.0, 0.0), 12.0, 20.0);
    render_without_ui(&mut renderer, stores.data(viewport, orthographic, &draws));
    check(renderer, "many_lights_orthographic", WIDTH, HEIGHT);
}

/// A uniform sky of 0.5 lights white as itself, on squares with no lights.
///
/// - A white metal shows 0.5, because what its GGX scatters more than once keeps its reflection
///   whole, as Cycles' Multiscatter GGX adds it.
/// - A white dielectric shows 0.5, smooth or rough: its coat reflects its albedo, and its base
///   gives off the rest (dielectric.slang).
/// - A smooth colored metal shows its color of the 0.5.
/// - A half occlusion map shows half.
/// - Unlit shows its color.
/// - A white dielectric of specular factor 0 shows 0.5, Lambertian: its coat reflects nothing.
///
/// A new sky image prefilters again once it shows.
pub(crate) fn a_uniform_sky_lights_white_as_itself() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 8;
    const WIDTH: u32 = SIDE * (SQUARES + 1);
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
    // 2 times the luminance of 0.25 gives 0.5, below where brighter values clamp.
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [2.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 0.25,
        rotation: 0.0,
    });
    let half_occluded = stores.textures.add(
        "occlusion",
        [4, 4],
        [[128, 255, 255, 255]; 16].as_flattened(),
        Texels::Map(Map::MetallicRoughness),
    );
    let half_occluded = Sampled::of(half_occluded.expect("an occlusion map"));
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let tint = Vec4::new(1.0, 0.5, 0.25, 1.0);
    let materials = [
        white,
        Material {
            workflow: metallic(0.0, 0.0),
            ..white
        },
        Material {
            workflow: metallic(1.0, 0.5),
            ..white
        },
        Material {
            workflow: metallic(1.0, 1.0),
            ..white
        },
        Material {
            base_color: tint,
            workflow: metallic(1.0, 0.0),
            ..white
        },
        Material {
            occlusion_texture: half_occluded,
            ..white
        },
        Material {
            base_color: Vec4::new(0.3, 0.3, 0.3, 1.0),
            unlit: true,
            ..white
        },
        Material {
            specular: 0.0,
            ..white
        },
    ];
    let at = |i: u32| Vec3::new(i as f32 - SQUARES as f32 / 2.0, 0.0, 0.0);
    let mut draws = Draws::default();
    for (i, material) in (0..).zip(&materials) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(at(i)), &draw, 0);
    }
    let viewport = filling([WIDTH, SIDE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    let occluded = 0.5 * 128.0 / 255.0;
    let expected = [
        [0.5; 3],
        [0.5; 3],
        [0.5; 3],
        [0.5; 3],
        [0.5 * tint.x, 0.5 * tint.y, 0.5 * tint.z],
        [occluded; 3],
        [0.3; 3],
        [0.5; 3],
        // The sky, past the squares.
        [0.5; 3],
    ];
    for (i, rgb) in (0..).zip(expected) {
        let [r, g, b] = rgb.map(encoded);
        let got = pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
        // A level's rounding and the table's sampling may take a smooth metal's reflection a
        // little off its color.
        let near = got
            .iter()
            .zip([r, g, b, 255])
            .all(|(&a, b)| a.abs_diff(b) <= 2);
        assert!(near, "square {i} shows {got:?}, not {rgb:?} encoded");
    }
    // The sky is prefiltered again once its texture's new image, of half the light, shows.
    let dimmer = [[math::to_half(1.0).to_ne_bytes(); 4]];
    let dimmer = dimmer.as_flattened().as_flattened().repeat(128 * 64);
    let replaced = stores
        .textures
        .replace("sky", sky, [128, 64], dimmer, Texels::Hdr);
    replaced.expect("another image");
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    for (i, quarter) in [(0, 0.25), (3, 0.25), (SQUARES, 0.25)] {
        let quarter = encoded(quarter);
        let got = pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
        assert!(
            close(got, [quarter, quarter, quarter, 255]),
            "square {i} shows {got:?} under the dimmer sky"
        );
    }
    shut_down(renderer);
}

/// The sky shows each way behind the world, seen through a narrow view.
///
/// The sky has a color each way, shown at luminance times exposure.
///
/// - Each diagonal round the horizon shows its middle-row column. The center faces +X, and a
///   quarter across faces -Z.
/// - Up and down show the top and bottom rows.
///
/// A BC6H block of one color shows as the GPU decodes it.
pub(crate) fn the_sky_shows_each_way_behind_the_world() {
    const SIZE: u32 = 3;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let colors = [
        [0.25, 0.0, 0.0],
        [0.0, 0.25, 0.0],
        [0.0, 0.0, 0.25],
        [0.25, 0.25, 0.0],
    ];
    let (top, bottom) = ([0.0, 0.25, 0.25], [0.125, 0.125, 0.125]);
    let sky = sky_texture(&mut stores.textures, [4, 3], |x, y| match y {
        0 => top,
        1 => colors[x as usize],
        _ => bottom,
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 8.0,
        rotation: 0.0,
    });
    let draws = Draws::default();
    let viewport = filling([SIZE, SIZE]);
    // Faces `way`. The position doesn't matter, because the sky is as far as can be.
    let looking = |way: Vec3| Viewpoint {
        position: DVec3::new(5.0, -3.0, 2.0),
        rotation: Quat::from_rotation_arc(Vec3::NEG_Z, way),
        projection: Projection::Perspective {
            fov: 0.1,
            near: 0.5,
        },
    };
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        looking(Vec3::X),
        &draws,
    );
    let ways = [
        (Vec3::new(-1.0, 0.0, -1.0), colors[0]),
        (Vec3::new(1.0, 0.0, -1.0), colors[1]),
        (Vec3::new(1.0, 0.0, 1.0), colors[2]),
        (Vec3::new(-1.0, 0.0, 1.0), colors[3]),
        (Vec3::Y, top),
        (Vec3::NEG_Y, bottom),
    ];
    for (way, color) in ways {
        let data = RenderData {
            exposure: 0.5,
            ..stores.data(viewport, looking(way.normalize()), &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        // 4 is a luminance of 8 times the exposure of 0.5.
        let [r, g, b] = color.map(|channel: f32| encoded(channel * 4.0));
        let got = pixel_at(&frame, SIZE, [1, 1]);
        assert!(
            close(got, [r, g, b, 255]),
            "looking {way}, {got:?}, not {color:?} times 4 encoded"
        );
    }
    // A BC6H mode 11 block. Its bits, from the lowest: the mode, 3, in 5 bits; two equal endpoints,
    // red, green and blue in 10 bits each; every index 0. Unsigned, a 10-bit endpoint other than 0
    // and 1023 decodes to the half float of bits 31 times it plus 15. Here that's about 0.125,
    // 0.0625 and 0.03125.
    let [r, g, b] = [396_u128, 363, 330];
    let block = (3 | r << 5 | g << 15 | b << 25 | r << 35 | g << 45 | b << 55).to_le_bytes();
    let replaced = (stores.textures).replace("sky", sky, [4, 4], &block[..], Texels::Bc6h);
    replaced.expect("a compressed sky");
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        looking(Vec3::X),
        &draws,
    );
    let data = RenderData {
        exposure: 0.5,
        ..stores.data(viewport, looking(Vec3::X), &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    let color = [r, g, b].map(|endpoint| math::from_half(31 * endpoint as u16 + 15));
    let [r, g, b] = color.map(|channel| encoded(channel * 4.0));
    let got = pixel_at(&frame, SIZE, [1, 1]);
    assert!(
        close(got, [r, g, b, 255]),
        "a BC6H sky shows {got:?}, not {color:?} times 4 encoded"
    );
    shut_down(renderer);
}

/// `lit_spheres_match_their_reference`'s spheres, lit only by a sky, match their reference.
///
/// The sky shows behind them: a blue zenith to a pale horizon over dark ground, and a bright sun
/// patch high to the upper left. They're seen through PBR Neutral.
pub(crate) fn sky_lit_spheres_match_their_reference() {
    const SIZE: u32 = 200;
    const STEPS: u32 = 5;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 9.0),
        projection: Projection::Perspective {
            fov: PI / 6.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let [width, height] = [128, 64];
    let sky = sky_texture(&mut stores.textures, [width, height], |x, y| {
        // How far up, from -1 straight down to 1 straight up, and round, from 0 at -X.
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        let round = (x as f32 + 0.5) / width as f32;
        let sun = (round - 0.15).abs() < 0.04 && (up - 0.6).abs() < 0.08;
        if sun {
            [40.0, 36.0, 30.0]
        } else if up > 0.0 {
            let pale = 1.0 - up;
            [0.3 + 0.6 * pale, 0.5 + 0.4 * pale, 1.0]
        } else {
            [0.12, 0.09, 0.06]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let sphere = sphere(&mut stores.meshes, 0.42, 24, 48);
    let mut draws = Draws::default();
    let step = |i: u32| i as f32 / (STEPS - 1) as f32;
    for row in 0..STEPS {
        for column in 0..STEPS {
            let material = Material {
                base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
                workflow: metallic(step(row), step(column)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
            let middle = (STEPS - 1) as f32 / 2.0;
            let at = Vec3::new(column as f32 - middle, middle - row as f32, 0.0);
            draws.push_draw(Mat4::from_translation(at), &draw, 0);
        }
    }
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    check(renderer, "sky_lit_spheres", SIZE, SIZE);
}

/// Squares show a part of shading or an image the frame makes, in place of light.
///
/// The frame would otherwise antialias, bloom and vignette. A part of shading shows as bytes
/// over 255. A shown image is black where nothing drew, and black for an image the frame doesn't
/// make. A frame of light after matches one before within 1. That frame is at TAA's next offset,
/// because showing frames resolve none, and lavapipe rounds some meshlet pixels otherwise there.
pub(crate) fn views_show_parts_of_shading_and_images_in_place_of_light() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 3;
    const WIDTH: u32 = SIDE * SQUARES;
    const HEIGHT: u32 = 2 * SIDE;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 0.25,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(0.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(1.0),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let color = Vec4::new(0.5, 0.25, 1.0, 1.0);
    let squares = [
        Material {
            base_color: color,
            workflow: metallic(0.25, 0.75),
            emissive: Vec3::new(0.5, 0.0, 0.0),
            ..Material::default()
        },
        Material {
            base_color: color,
            unlit: true,
            ..Material::default()
        },
        Material {
            base_color: color,
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::splat(0.04),
                glossiness: 0.5,
            },
            ..Material::default()
        },
    ];
    let square = model_square(&mut stores.meshes);
    let mut draws = Draws::default();
    for (i, material) in (0_u32..).zip(&squares) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let at = Vec3::new(i as f32 - (SQUARES - 1) as f32 / 2.0, 0.0, 0.0);
        draws.push_draw(Mat4::from_translation(at), &draw, u64::from(i) + 1);
    }
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frame = |view_mode| {
        let data = RenderData {
            view_mode,
            antialiasing: Antialiasing::Taa,
            bloom: 1.0,
            lens: Lens {
                vignette: 1.0,
                ..Lens::NONE
            },
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let lit = frame(None);
    let square = |frame: &[u8], i: u32| pixel_at(frame, WIDTH, [i * SIDE + SIDE / 2, SIDE]);
    let above = |frame: &[u8]| pixel_at(frame, WIDTH, [SIDE / 2, 2]);
    let near = |got: [u8; 4], [r, g, b]: [u8; 3]| {
        got.iter()
            .zip([r, g, b, 255])
            .all(|(&a, b)| a.abs_diff(b) <= 1)
    };
    let value = |value: f32| (value * 255.0).round() as u8;
    let encoded_color = [encoded(0.5), encoded(0.25), encoded(1.0)];
    let up = [128, 128, 255];
    // The second square, the unlit one, shows only its base color.
    let parts = [
        (
            Channel::BaseColor,
            [encoded_color, encoded_color, encoded_color],
        ),
        (Channel::Normal, [up, [0; 3], up]),
        (Channel::VertexNormal, [up, [0; 3], up]),
        (Channel::Metallic, [[value(0.25); 3], [0; 3], [0; 3]]),
        (
            Channel::Roughness,
            [[value(0.75); 3], [0; 3], [value(0.5); 3]],
        ),
        (Channel::Occlusion, [[255; 3], [0; 3], [255; 3]]),
        (Channel::Emissive, [[encoded(0.5), 0, 0], [0; 3], [0; 3]]),
        // 0.04 mixed with the color by how metallic it is, and the specular color.
        (
            Channel::SpecularColor,
            [
                [encoded(0.155), encoded(0.0925), encoded(0.28)],
                [0; 3],
                [encoded(0.04); 3],
            ],
        ),
    ];
    for (channel, expected) in parts {
        let shown = frame(Some(ViewMode::Shading(channel)));
        for (i, expected) in (0..).zip(expected) {
            let got = square(&shown, i);
            assert!(
                near(got, expected),
                "{channel:?} shows square {i} as {got:?}, not {expected:?}"
            );
        }
        assert_eq!(above(&shown), [0, 0, 0, 255], "{channel:?} shows a sky");
    }
    // Light, which the lit square takes and the unlit one doesn't.
    for channel in [Channel::DirectLight, Channel::SkyLight] {
        let shown = frame(Some(ViewMode::Shading(channel)));
        let [lit_square, unlit] = [square(&shown, 0), square(&shown, 1)];
        assert!(
            lit_square[..3].iter().any(|&channel| channel > 8) && unlit == [0, 0, 0, 255],
            "{channel:?} shows the lit square as {lit_square:?} and the unlit one as {unlit:?}"
        );
    }
    let depth = frame(Some(ViewMode::Image("view depth")));
    let [r, g, b, _] = square(&depth, 0);
    assert!(r > 0 && r == g && g == b, "the depth shows {:?}", [r, g, b]);
    assert_eq!(above(&depth), [0, 0, 0, 255], "where nothing drew");
    let ids = frame(Some(ViewMode::Image("view ids")));
    let colors = [0, 1, 2].map(|i| square(&ids, i));
    assert!(
        colors[0] != colors[1] && colors[1] != colors[2] && colors.iter().all(|c| c[..3] != [0; 3]),
        "the IDs show as {colors:?}"
    );
    assert_eq!(above(&ids), [0, 0, 0, 255], "where no ID drew");
    // Images of the passes after the view's, drawn without antialiasing, at the middle square.
    // The vignette leaves the middle square bright.
    for name in ["bloom 1", "view lensed"] {
        let shown = frame(Some(ViewMode::Image(name)));
        let got = square(&shown, 1);
        assert!(
            got[..3].iter().any(|&channel| channel > 8),
            "{name} shows the middle square as {got:?}"
        );
    }
    // And the sky behind, in the colors as drawn: its gray of luminance 0.25, not the clear color.
    let colors = frame(Some(ViewMode::Image("view colors")));
    let [r, g, b, _] = above(&colors);
    assert!(
        r == g && g == b && r > 100,
        "the sky shows behind the colors as {:?}",
        [r, g, b]
    );
    let missing = frame(Some(ViewMode::Image("no such image")));
    assert!(
        missing.chunks(4).all(|pixel| pixel == [0, 0, 0, 255]),
        "an image the frame doesn't make shows black"
    );
    // Antialiased afresh, at the offset after the one `lit` was drawn at.
    let again = frame(None);
    for at in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| [x, y])) {
        let (got, was) = (pixel_at(&again, WIDTH, at), pixel_at(&lit, WIDTH, at));
        assert!(
            close(got, was),
            "the light shows again at {at:?} as {got:?}, not {was:?}"
        );
    }
    // The images a show finds, each name once. Showing an image finds the game's frame's images
    // except the show's own. Showing shading finds none after the view's passes. An antialiased
    // frame finds none of antialiasing's.
    let mut listed = |view_mode, antialiasing| {
        let data = RenderData {
            view_mode,
            antialiasing,
            bloom: 1.0,
            lens: Lens {
                vignette: 1.0,
                ..Lens::NONE
            },
            list_images: true,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        renderer.images().to_vec()
    };
    let named =
        |listed: &[FrameImage], name| listed.iter().find(|image| image.name == name).copied();
    let images = listed(Some(ViewMode::Image("view depth")), Antialiasing::Taa);
    let depth = FrameImage {
        name: "view depth",
        kind: ImageKind::Depth,
        size: [WIDTH, HEIGHT],
    };
    assert_eq!(named(&images, "view depth"), Some(depth), "{images:?}");
    let kind = |name| named(&images, name).map(|image| image.kind);
    assert_eq!(kind("view ids"), Some(ImageKind::Ids), "{images:?}");
    assert_eq!(kind("view colors"), Some(ImageKind::Hdr), "{images:?}");
    let bloom = named(&images, "bloom 1").map(|image| image.size);
    assert_eq!(bloom, Some([WIDTH / 2, HEIGHT / 2]), "{images:?}");
    assert!(named(&images, "view lensed").is_some(), "{images:?}");
    assert!(named(&images, "view shown").is_none(), "the show's own");
    let mut names: Vec<_> = images.iter().map(|image| image.name).collect();
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count, "each once: {images:?}");
    let shading = listed(
        Some(ViewMode::Shading(Channel::Roughness)),
        Antialiasing::Taa,
    );
    assert!(named(&shading, "view depth").is_some(), "{shading:?}");
    assert!(named(&shading, "bloom 1").is_none(), "{shading:?}");
    for antialiasing in [Antialiasing::Taa, Antialiasing::Smaa] {
        let lit = listed(None, antialiasing);
        assert!(
            named(&lit, "bloom 1").is_some(),
            "{antialiasing:?}: {lit:?}"
        );
        let names = [
            "view resolved",
            "smaa edges",
            "smaa weights",
            "view antialiased",
        ];
        for name in names {
            assert!(named(&lit, name).is_none(), "{antialiasing:?}: {lit:?}");
        }
    }
    shut_down(renderer);
}

/// A part of shading shows what models draw: sprites, circles and glyphs as an unlit material
/// does, and no particles. The canvas shows its light, because it's the game's UI.
///
/// Before a lit square stand a sprite, a circle, a glyph and an emitter's additive particles,
/// which brighten the square in its light. In its base color the three show their colors, and the
/// square shows through the particles. In its normal the three are black, and the square's normal
/// shows through the particles. A sprite on the canvas shows its color in both.
pub(crate) fn a_part_of_shading_shows_no_particles_and_unlit_draws_as_unlit_materials() {
    const SIDE: u32 = 16;
    const WIDTH: u32 = 4 * SIDE;
    const HEIGHT: u32 = 2 * SIDE;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A unit is a side, 16 pixels.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(0.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(1.0),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let square = model_square(&mut stores.meshes);
    let lit = Material {
        base_color: Vec4::new(0.5, 0.25, 1.0, 1.0),
        workflow: metallic(0.25, 0.75),
        ..Material::default()
    };
    let lit = stores.materials.add(&lit);
    let model = MeshDraw::with_material(square, lit, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(Mat4::from_scale(Vec3::new(8.0, 4.0, 1.0)), &model, 1);
    // Every texel inside a glyph's edges, so a glyph fills its quad.
    let field = stores
        .textures
        .add("field", [4, 4], vec![255; 64], Texels::Data);
    let field = field.expect("a field");
    // A unit across, in the top row, from the left.
    let placed = |i: u32| Mat4::from_translation(Vec3::new(i as f32 - 1.5, 0.5, 1.0));
    let colors = [
        Vec4::new(0.9, 0.2, 0.1, 1.0),
        Vec4::new(0.2, 0.8, 0.3, 1.0),
        Vec4::new(0.3, 0.4, 0.9, 1.0),
    ];
    let sprite = Sprite {
        color: colors[0],
        ..Sprite::default()
    };
    draws.push_sprite(placed(0), sprite);
    let circle = Circle {
        color: colors[1],
        thickness: 1.0,
        fade: 0.0,
    };
    draws.push_circle(&mut stores.shaders, placed(1), circle);
    let glyph = Glyph {
        color: colors[2],
        field,
        rect: [Vec2::ZERO, Vec2::ONE],
        range: 4.0,
        grow: 0.0,
        softness: 0.0,
        under: None,
    };
    draws.extend_glyphs(&mut stores.shaders, std::iter::once((placed(2), glyph, 0)));
    let at = placed(3);
    let emission = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [10.0; 2],
        spin: [0.0; 2],
        acceleration: Vec3::ZERO,
        drag: 0.0,
        size: [1.0; 2],
        color: [Vec4::new(1.0, 0.1, 0.1, 0.5); 2],
        texture: Some(Texture::WHITE),
        cells: [1, 1],
        additive: true,
        lit: false,
        stretch: 0.0,
        softness: 0.0,
    };
    let births = Births {
        first: 0,
        count: 1,
        time: 0.0,
        every: 1.0,
        from: at,
        to: at,
        along: 0.0,
        step: 1.0 / 16.0,
    };
    draws.push_particles(Particles {
        id: 9,
        fresh: false,
        most: 64,
        now: 16.0,
        tick: 1.0 / 64.0,
        births,
        bursts: Bursts::none(at),
        emission,
    });
    // In pixels from the view's bottom left: the bottom left side.
    let mut canvas = Draws::default();
    let hud = Vec4::new(0.9, 0.8, 0.2, 1.0);
    let corner = Mat4::from_translation(Vec3::new(8.0, 8.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    canvas.push_sprite(
        corner,
        Sprite {
            color: hud,
            ..Sprite::default()
        },
    );
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frame = |view_mode| {
        let data = RenderData {
            view_mode,
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    // The top row's middles, left to right, then the square below them and the canvas's sprite.
    let top = |frame: &[u8], i: u32| pixel_at(frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
    let below = |frame: &[u8]| pixel_at(frame, WIDTH, [3 * SIDE + SIDE / 2, SIDE + SIDE / 2]);
    let hud_at = |frame: &[u8]| pixel_at(frame, WIDTH, [SIDE / 2, SIDE + SIDE / 2]);
    let rgb = |color: Vec4| [color.x, color.y, color.z].map(encoded);
    let near = |got: [u8; 4], [r, g, b]: [u8; 3]| close(got, [r, g, b, 255]);
    let light = frame(None);
    assert_ne!(
        top(&light, 3),
        below(&light),
        "the particles brighten the square in its light"
    );
    let square_color = rgb(Vec4::new(0.5, 0.25, 1.0, 1.0));
    let up = [128, 128, 255];
    for (channel, unlit, square) in [
        (Channel::BaseColor, colors.map(rgb), square_color),
        (Channel::Normal, [[0; 3]; 3], up),
    ] {
        let shown = frame(Some(ViewMode::Shading(channel)));
        for (i, expected) in (0..).zip(unlit) {
            let got = top(&shown, i);
            assert!(
                near(got, expected),
                "{channel:?} shows draw {i} as {got:?}, not {expected:?}"
            );
        }
        let (got, under) = (top(&shown, 3), below(&shown));
        assert!(
            near(got, square) && near(under, square),
            "{channel:?} shows the square as {under:?}, and through the particles as {got:?}"
        );
        let got = hud_at(&shown);
        assert!(
            near(got, rgb(hud)),
            "{channel:?} shows the canvas's sprite as {got:?}"
        );
    }
    shut_down(renderer);
}

pub(crate) fn the_light_shows_as_what_surfaces_diffuse_and_what_they_reflect() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 3;
    const WIDTH: u32 = SIDE * SQUARES;
    const HEIGHT: u32 = 2 * SIDE;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 0.25,
        rotation: 0.0,
    });
    // From the viewpoint, so each highlight faces it.
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: Vec3::splat(1.0),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    // A dielectric, a metal and an unlit square.
    let squares = [
        Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, 0.5),
            ..Material::default()
        },
        Material {
            base_color: Vec4::new(0.4, 0.4, 0.4, 1.0),
            workflow: metallic(1.0, 0.5),
            ..Material::default()
        },
        Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            unlit: true,
            ..Material::default()
        },
    ];
    let square = model_square(&mut stores.meshes);
    let mut draws = Draws::default();
    for (i, material) in (0_u32..).zip(&squares) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let at = Vec3::new(i as f32 - (SQUARES - 1) as f32 / 2.0, 0.0, 0.0);
        draws.push_draw(Mat4::from_translation(at), &draw, u64::from(i) + 1);
    }
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Each square's linear light in `channel`, untonemapped.
    let mut light = |channel| {
        let data = RenderData {
            view_mode: Some(ViewMode::Shading(channel)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        [0, 1, 2].map(|i| {
            let [r, g, b, _] = pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE]);
            [r, g, b].map(decoded)
        })
    };
    let [direct, sky, reflection, diffuse, specular] = [
        Channel::DirectLight,
        Channel::SkyLight,
        Channel::Reflection,
        Channel::DiffuseLight,
        Channel::SpecularLight,
    ]
    .map(&mut light);
    // Within the 8-bit rounding of the five values.
    for i in 0..2 {
        for c in 0..3 {
            let parts = direct[i][c] + sky[i][c] + reflection[i][c];
            let split = diffuse[i][c] + specular[i][c];
            assert!(
                (parts - split).abs() <= 0.01,
                "square {i} diffuses {:?} and reflects {:?}, which add up to {split}, not {parts}, \
                 its lights' {:?}, its sky's {:?} and its reflection's {:?}",
                diffuse[i],
                specular[i],
                direct[i],
                sky[i],
                reflection[i]
            );
        }
    }
    // The dielectric's highlight, about 0.05, plus the sky's 0.01.
    assert!(
        specular[0].iter().all(|&c| c > 0.04),
        "the dielectric reflects {:?}",
        specular[0]
    );
    assert_eq!(diffuse[1], [0.0; 3], "the metal diffuses nothing");
    assert!(
        specular[1].iter().all(|&c| c > 0.3),
        "the metal reflects {:?}",
        specular[1]
    );
    assert_eq!(
        [diffuse[2], specular[2]],
        [[0.0; 3]; 2],
        "what's unlit takes no light"
    );
    shut_down(renderer);
}

/// A mirror-smooth ball reflects about the same light wherever it falls within a pixel.
///
/// The ball is 8 pixels across and lit from the view. Its roughness widens by how far its normal
/// turns across each pixel. Unwidened, its highlight is far narrower than a pixel. Widened, the
/// highlight spreads over pixels, rather than lighting one pixel only where the pixel's center hits
/// the highlight.
pub(crate) fn a_small_smooth_balls_highlight_holds_as_it_moves_within_a_pixel() {
    const SIZE: u32 = 32;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 16 pixels a unit; the view's center between four pixels.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let ball = sphere(&mut stores.meshes, 0.25, 24, 48);
    let material = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.0),
        ..Material::default()
    });
    let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: Vec3::splat(0.05),
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let viewport = filling([SIZE, SIZE]);
    // The red light the ball reflects, summed over the view, with its center `offset` pixels right
    // of and below the view's: a pixel's center at 0.5.
    let mut reflected = |offset: f32| {
        let mut draws = Draws::default();
        let at = Vec3::new(offset, -offset, 0.0) / 16.0;
        draws.push_draw(Mat4::from_translation(at), &draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            view_mode: Some(ViewMode::Shading(Channel::SpecularLight)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let pixels = frame.as_chunks::<4>().0.iter();
        pixels.map(|pixel| decoded(pixel[0])).sum::<f32>()
    };
    let sums = [0.0, 0.25, 0.5, 0.75].map(&mut reflected);
    let mean = sums.iter().sum::<f32>() / 4.0;
    assert!(mean > 0.1, "the ball reflects {sums:?}");
    for sum in sums {
        assert!(
            (sum / mean - 1.0).abs() < 0.1,
            "the ball reflects {sums:?} as it moves by quarters of a pixel"
        );
    }
    shut_down(renderer);
}

/// A masked texture of scattered leaves covers about the same share of its square at 8 pixels
/// across as at 64, its size in texels.
///
/// Its levels' alpha is scaled to keep the share at the cutoff. Averaged alpha would fall under the
/// cutoff and draw almost nothing.
pub(crate) fn a_masked_textures_coverage_holds_as_it_shrinks() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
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
    // Three texels in ten opaque, scattered by a hash (lowbias32).
    let hash = math::lowbias32;
    let leaves: Vec<u8> = (0..SIZE * SIZE)
        .flat_map(|i| [255, 255, 255, if hash(i) % 10 < 3 { 255 } else { 0 }])
        .collect();
    let mipmaps = Mipmaps::Coverage { cutoff: 128 };
    let leaves = stores
        .textures
        .add("leaves", [SIZE, SIZE], &leaves, mipmaps);
    let material = stores.materials.add(&Material {
        base_color_texture: Sampled::of(leaves.expect("a texture")),
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        unlit: true,
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let draw = MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
    let viewport = filling([SIZE, SIZE]);
    // The share of the square's pixels drawn, `across` pixels a side, on pixels' edges.
    let mut covered = |across: u32| {
        let mut draws = Draws::default();
        let scale = Vec3::splat(across as f32 / SIZE as f32);
        draws.push_draw(Mat4::from_scale(scale), &draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let frame = frame_pixels(&mut renderer);
        let drawn = frame
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[0] > 128);
        drawn.count() as f32 / (across * across) as f32
    };
    let [large, small] = [SIZE, 8].map(&mut covered);
    assert!(large > 0.25, "the leaves cover {large} at {SIZE} pixels");
    assert!(
        (small - large).abs() < 0.1,
        "the leaves cover {large} at {SIZE} pixels and {small} at 8"
    );
    shut_down(renderer);
}

/// A bumpy plane's highlight keeps its brightness at 128 and 16 pixels across as at 256.
///
/// The plane is lit and seen head on. 16 pixels is its normal map's fifth level, 128 its second and
/// 256 its first. The normals' spread under each texel widens the roughness: in the
/// metallic-roughness map's levels ([`gg_renderer::widen_by_normals`]), or without such a map from a
/// texture of its own ([`gg_renderer::normal_spread`]). Widened, the small plane's highlight still
/// reads about 25% brighter, on an RTX 4090 and on lavapipe, so the test allows 50%. Unwidened, the
/// averaged normals are flat, and it's 7.7 times as bright. Seen orthographically, only the levels
/// differ.
pub(crate) fn a_bumpy_planes_highlight_holds_as_it_shrinks() {
    const SIZE: u32 = 256;
    let mut renderer = renderer(SIZE, SIZE);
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
    // Slopes across and down of about 0.15, each the sum of three uniform hashes (lowbias32).
    let hash = math::lowbias32;
    let slope = |i: u32| {
        let uniform = |n: u32| (hash(3 * i + n) as f32 / u32::MAX as f32) - 0.5;
        let slope = 0.3 * (uniform(0) + uniform(1) + uniform(2));
        ((slope + 1.0) / 2.0 * 255.0).round() as u8
    };
    let normals: Vec<u8> = (0..SIZE * SIZE)
        .flat_map(|i| [slope(2 * i), slope(2 * i + 1), 255, 255])
        .collect();
    // Roughness 0.3, not metallic.
    let mut surface = [255, 77, 0, 255].repeat((SIZE * SIZE) as usize);
    gg_renderer::add_map_mipmaps(&mut surface, [SIZE, SIZE]);
    let paired = gg_renderer::widen_by_normals(&mut surface, [SIZE; 2], &normals, [SIZE; 2], 1.0);
    assert!(paired);
    let texels = Texels::Map(Map::Normal);
    let spread = gg_renderer::normal_spread([SIZE; 2], &normals, texels, 1.0);
    let textures = &mut stores.textures;
    let normals = textures.add("bumps", [SIZE; 2], &normals, texels);
    let spread = textures.add("spread", [SIZE / 4; 2], &spread, Texels::MaskLevels);
    let surface = textures.add(
        "rough",
        [SIZE; 2],
        &surface,
        Texels::MapLevels(Map::MetallicRoughness),
    );
    let mapped = Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 1.0),
        metallic_roughness_texture: Sampled::of(surface.expect("a texture")),
        normal_texture: Some(Sampled::of(normals.expect("a texture"))),
        ..Material::default()
    };
    let unmapped = Material {
        workflow: metallic(0.0, 77.0 / 255.0),
        metallic_roughness_texture: Sampled::WHITE,
        normal_spread: Some(spread.expect("a texture")),
        ..mapped
    };
    let square = model_square(&mut stores.meshes);
    let [mapped, unmapped] = [mapped, unmapped].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: Vec3::ONE,
        range: None,
        shadow_distance: None,
        size: 0.0,
    }];
    let viewport = filling([SIZE, SIZE]);
    // The mean red light the plane reflects, `across` pixels a side, on pixels' edges.
    let mut reflected = |draw: &MeshDraw, across: u32| {
        let mut draws = Draws::default();
        let scale = Vec3::splat(across as f32 / SIZE as f32);
        draws.push_draw(Mat4::from_scale(scale), draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            view_mode: Some(ViewMode::Shading(Channel::SpecularLight)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let pixels = frame.as_chunks::<4>().0.iter();
        pixels.map(|pixel| decoded(pixel[0])).sum::<f32>() / (across * across) as f32
    };
    for (draw, spread) in [
        (mapped, "its surface map's levels"),
        (unmapped, "a texture"),
    ] {
        let sizes = [SIZE, 128, 16];
        let [large, half, small] = sizes.map(|across| reflected(&draw, across));
        assert!(large > 0.01, "the plane reflects {large} at {SIZE} pixels");
        assert!(
            (small / large - 1.0).abs() < 0.5 && (half / large - 1.0).abs() < 0.5,
            "the plane reflects {large}, {half} and {small} at {sizes:?} pixels, its spread in \
             {spread}"
        );
    }
    shut_down(renderer);
}

/// KHR_materials_pbrSpecularGlossiness shades like its metallic-roughness equal, where one exists.
///
/// - Roughness is 1 less glossiness.
/// - A map's sRGB specular and alpha glossiness act as factors.
///
/// A metal shows at least what its specular-glossiness equal shows, and more where it's rough: only
/// a metallic-roughness metal adds the light its GGX scatters more than once, as paths traced add
/// it. A dielectric has none: a metallic-roughness one is a coat over its base (dielectric.slang),
/// where a specular-glossiness one keeps glTF's BRDF, whose diffuse
/// [`lights_shade_as_the_brdf_defines`] checks.
pub(crate) fn specular_glossiness_shades_as_its_metallic_roughness_equal() {
    const SIDE: u32 = 40;
    const SPHERES: u32 = 3;
    const WIDTH: u32 = SIDE * SPHERES;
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
    let [width, height] = [64, 32];
    let sky = sky_texture(&mut stores.textures, [width, height], |_, y| {
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        if up > 0.0 {
            [0.4, 0.6, 1.0]
        } else {
            [0.15, 0.1, 0.05]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let sun = RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(1.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(2.0),
        range: None,
        shadow_distance: None,
        size: 0.0,
    };
    let point = RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(-1.0, 1.0, 2.0),
        color: Vec3::splat(3.0),
        ..sun
    };
    stores.lights = vec![sun, point];
    // Specular about 0.5 (sRGB) and glossiness 0.6, as a map holds them.
    let [specular_byte, glossiness_byte] = [188, 153];
    let specular = decoded(specular_byte);
    let glossiness = f32::from(glossiness_byte) / 255.0;
    let texel = [specular_byte, specular_byte, specular_byte, glossiness_byte];
    let map = stores.textures.add(
        "specular-glossiness",
        [4, 4],
        [texel; 16].as_flattened(),
        Texels::Color(Mipmaps::None),
    );
    let map = Sampled::of(map.expect("a map"));
    let color = Vec4::new(0.9, 0.45, 0.2, 1.0);
    let glossy = |color: Vec4, specular: Vec3, glossiness: f32| Material {
        base_color: color,
        workflow: Workflow::SpecularGlossiness {
            specular,
            glossiness,
        },
        ..Material::default()
    };
    let rough = |metallic_: f32, roughness: f32| Material {
        base_color: color,
        workflow: metallic(metallic_, roughness),
        ..Material::default()
    };
    let black = Vec4::new(0.0, 0.0, 0.0, 1.0);
    let pairs = [
        (rough(1.0, 0.3), glossy(black, color.truncate(), 0.7)),
        (rough(1.0, 0.8), glossy(black, color.truncate(), 0.2)),
        (
            glossy(color, Vec3::splat(specular), glossiness),
            Material {
                metallic_roughness_texture: map,
                ..glossy(color, Vec3::ONE, 1.0)
            },
        ),
    ];
    let sphere = sphere(&mut stores.meshes, 0.42, 24, 48);
    let at = |i: u32| Vec3::new(i as f32 - (SPHERES - 1) as f32 / 2.0, 0.0, 0.0);
    let viewport = filling([WIDTH, SIDE]);
    let mut frames = Vec::new();
    for second in [false, true] {
        let mut draws = Draws::default();
        for (i, &(equal, material)) in (0..).zip(&pairs) {
            let material = stores
                .materials
                .add(if second { &material } else { &equal });
            let draw =
                MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
            draws.push_draw(Mat4::from_translation(at(i)), &draw, 0);
        }
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        frames.push(frame_pixels(&mut renderer));
    }
    let middle = |frame: &[u8], i: u32| pixel_at(frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
    assert_ne!(
        middle(&frames[0], 0),
        middle(&frames[0], 2),
        "a metal and a specular-glossiness sphere show alike: the spheres didn't draw"
    );
    let pixels = |frame: &[u8]| frame.as_chunks::<4>().0.to_vec();
    // The metals', the first and second pairs.
    let metal = |x: u32| x / SIDE < 2;
    let differ = (pixels(&frames[0]).into_iter().zip(pixels(&frames[1])))
        .enumerate()
        .find(|&(i, (equal, glossy))| {
            if metal(i as u32 % WIDTH) {
                let at_most = |(&glossy, at_least): (&u8, u8)| glossy <= at_least.saturating_add(1);
                !glossy.iter().zip(equal).all(at_most)
            } else {
                !close(glossy, equal)
            }
        });
    if let Some((i, (equal, glossy))) = differ {
        let [x, y] = [i as u32 % WIDTH, i as u32 / WIDTH];
        panic!(
            "sphere {}'s pixel ({x}, {y}) shows {glossy:?} of specular-glossiness, where its \
             equal shows {equal:?}",
            x / SIDE
        );
    }
    let rough_metal = |frame: &[u8]| middle(frame, 1).map(u16::from);
    assert!(
        (rough_metal(&frames[0]).iter().zip(rough_metal(&frames[1]))).any(|(&a, b)| a > b + 1),
        "the rough metal adds no light scattered more than once"
    );
    shut_down(renderer);
}

/// A sky's sun lights once, as a light of what it adds over the sky round it.
///
/// - A floor under a plate shows as under the sunless sky lit by that light. The plate's shadow
///   falls away from the sun.
/// - A directional light shining another way gives way to the sun.
/// - Without a directional light, the sun casts no shadow.
///
/// This holds alike for a sun past 10⁷ cd/m² and one a thousandth as bright. Both are found only
/// by contrast.
pub(crate) fn a_skys_sun_lights_once() {
    const SIZE: u32 = 64;
    const SKY: [u32; 2] = [512, 256];
    const SUN: [u32; 2] = [256, 40];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| [(32.0 + 8.0 * x) as u32, (32.0 + 8.0 * z) as u32];
    // The texel's 6,260, over about 7.2 × 10⁻⁵ sr, lights the floor more than the sky's 0.1. The
    // sky's light keeps the texel to that 0.1.
    let texel = |sun: bool| {
        move |x, y| {
            if sun && [x, y] == SUN {
                [6260.0; 3]
            } else {
                [0.1; 3]
            }
        }
    };
    let sky = sky_texture(&mut stores.textures, SKY, texel(true));
    // The way toward the sun's texel's center, as the image maps ways: 61° up and along +X. Then
    // the solid angle the texel covers.
    let across = ((SUN[0] as f32 + 0.5) / SKY[0] as f32 - 0.5) * 2.0 * PI;
    let down = (SUN[1] as f32 + 0.5) / SKY[1] as f32 * PI;
    let (sin, cos) = (math::libm::sinf, math::libm::cosf);
    let to_sun = Vec3::new(cos(across) * sin(down), cos(down), sin(across) * sin(down));
    let solid_angle = 2.0 * PI * PI / (SKY[0] * SKY[1]) as f32 * sin(down);
    // A floor, and a unit plate 2 above its middle. The sun shadows the floor about a unit along
    // -X, and the other light a unit along -Z.
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let draw = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &draw, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(0.0, 2.0, 0.0)), &draw, 0);
    let [from_sun, from_other, open] = [at(-1.1, 0.0), at(0.0, -1.0), at(2.0, 2.0)];
    // A texel of 1 is 10⁶ cd/m², then 10³: the sun's 6.26 × 10⁹, then 6.26 × 10⁶.
    for scale in [1.0, 1.0e-3] {
        let luminance = 1.0e6 * scale;
        // The light the sun stands for, and one twice as bright another way.
        let found = RenderLight {
            color: Vec3::splat((6260.0 - 0.1) * solid_angle * luminance),
            ..sun(-to_sun, Some(100.0))
        };
        let other = RenderLight {
            color: found.color * 2.0,
            ..sun(Vec3::new(0.0, -2.0, -1.0), Some(100.0))
        };
        // The sky at 0.2 on the floor. The sun reads back two frames after the sky's prefiltered,
        // and lights from the frame after.
        let floor_shows = |renderer: &mut Renderer, stores: &mut Stores| {
            settle(renderer, stores, viewport, viewpoint, &draws);
            for _ in 0..6 {
                let data = RenderData {
                    exposure: 2.0e-6 / scale,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(renderer, data);
            }
            frame_pixels(renderer)
        };
        let with = sky_pixels(SKY, texel(true));
        let replaced = (stores.textures).replace("sky", sky, SKY, with, Texels::Hdr);
        replaced.expect("a sky with its sun");
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance,
            rotation: 0.0,
        });
        stores.lights = vec![other];
        let given_way = floor_shows(&mut renderer, &mut stores);
        stores.lights.clear();
        let alone = floor_shows(&mut renderer, &mut stores);
        let without = sky_pixels(SKY, texel(false));
        let replaced = (stores.textures).replace("sky", sky, SKY, without, Texels::Hdr);
        replaced.expect("a sky without its sun");
        stores.lights = vec![found];
        let lit = floor_shows(&mut renderer, &mut stores);
        let pixel = |frame: &[u8], at| pixel_at(frame, SIZE, at);
        assert!(
            pixel(&lit, from_sun)[0] + 32 <= pixel(&lit, open)[0],
            "at {scale}, lit by the light the sun stands for, the plate's shadow shows {:?}, too \
             near the open floor's {:?}",
            pixel(&lit, from_sun),
            pixel(&lit, open)
        );
        for (name, at) in [("sun's", from_sun), ("other's", from_other), ("open", open)] {
            let [got, want] = [pixel(&given_way, at), pixel(&lit, at)];
            assert!(
                close(got, want),
                "at {scale}, under the sky with its sun and a light another way, the floor shows \
                 {got:?} at the {name} shadow, where under the sunless sky lit by the sun's light \
                 it shows {want:?}"
            );
        }
        let [shadowless, want] = [pixel(&alone, from_sun), pixel(&lit, open)];
        assert!(
            close(shadowless, want),
            "at {scale}, under the sky with its sun alone, the floor shows {shadowless:?} where \
             the plate would shadow it, not the open floor's {want:?}"
        );
    }
    shut_down(renderer);
}

/// A cloud's lit edge, 20 times the sky round it, isn't a sun.
///
/// The sky's light keeps the cloud whole. A directional light lights as given, and the cloud adds
/// to it.
pub(crate) fn a_skys_bright_cloud_isnt_its_sun() {
    const SIZE: u32 = 8;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 1.0, 10.0);
    // A cloud 16 texels square round (256, 64), 45° up. Its middle is 20 times the sky and the rest
    // 19, so the middle is the brightest texel. The 4° round it, which a sun would take, is most of
    // the cloud. The cloud adds about a tenth to the sky's light on the floor.
    let texel = |cloud: bool| {
        move |x: u32, y: u32| {
            if cloud && (248..264).contains(&x) && (56..72).contains(&y) {
                if [x, y] == [256, 64] {
                    [2.0; 3]
                } else {
                    [1.9; 3]
                }
            } else {
                [0.1; 3]
            }
        }
    };
    let sky = sky_texture(&mut stores.textures, SKY, texel(true));
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        color: Vec3::splat(1.0e5),
        ..sun(Vec3::NEG_Y, None)
    }];
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(2.0, Vec3::ZERO), &floor, 0);
    let viewport = filling([SIZE, SIZE]);
    // The sky at 0.2 on the floor, the light about 0.06 more. A sun would read back two frames
    // after the sky's prefiltered, and light from the frame after.
    let floor_shows = |renderer: &mut Renderer, stores: &mut Stores| {
        settle(renderer, stores, viewport, viewpoint, &draws);
        for _ in 0..6 {
            let data = RenderData {
                exposure: 2.0e-6,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        pixel_at(&frame_pixels(renderer), SIZE, [SIZE / 2, SIZE / 2])
    };
    let clouded = floor_shows(&mut renderer, &mut stores);
    let clear = sky_pixels(SKY, texel(false));
    let replaced = (stores.textures).replace("sky", sky, SKY, clear, Texels::Hdr);
    replaced.expect("a sky without its cloud");
    let clear = floor_shows(&mut renderer, &mut stores);
    assert!(
        clouded[0] >= clear[0] + 4,
        "lit by the light and the sky, the floor shows {clouded:?} under the cloud, too near \
         {clear:?} under the clear sky"
    );
    shut_down(renderer);
}

/// A starry sky has no sun, though each star outshines the black round it any number of times.
///
/// No star holds the share of the sky's light a sun must, so a directional light lights as given.
pub(crate) fn a_starry_sky_has_no_sun() {
    const SIZE: u32 = 8;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 1.0, 10.0);
    // 112 stars of 0.1 on black, 22.5° apart across and down, none within 22° of a pole. Each
    // holds at most 1.2% of the sky's light, and adds under a tenth of a level to the floor.
    let texel = |stars: bool| {
        move |x: u32, y: u32| {
            if stars && x.is_multiple_of(32) && y.is_multiple_of(32) && (32..=224).contains(&y) {
                [0.1; 3]
            } else {
                [0.0; 3]
            }
        }
    };
    let sky = sky_texture(&mut stores.textures, SKY, texel(true));
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        color: Vec3::splat(1.0e5),
        ..sun(Vec3::NEG_Y, None)
    }];
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(2.0, Vec3::ZERO), &floor, 0);
    let viewport = filling([SIZE, SIZE]);
    // The light at about 0.06 on the floor. A sun would read back two frames after the sky's
    // prefiltered, and light from the frame after in the light's place.
    let floor_shows = |renderer: &mut Renderer, stores: &mut Stores| {
        settle(renderer, stores, viewport, viewpoint, &draws);
        for _ in 0..6 {
            let data = RenderData {
                exposure: 2.0e-6,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        pixel_at(&frame_pixels(renderer), SIZE, [SIZE / 2, SIZE / 2])
    };
    let starry = floor_shows(&mut renderer, &mut stores);
    let black = sky_pixels(SKY, texel(false));
    let replaced = (stores.textures).replace("sky", sky, SKY, black, Texels::Hdr);
    replaced.expect("a sky without its stars");
    let black = floor_shows(&mut renderer, &mut stores);
    assert!(
        close(starry, black),
        "lit by the light, the floor shows {starry:?} under the stars, where under a black sky \
         it shows {black:?}: a star lit in the light's place"
    );
    shut_down(renderer);
}

/// An image sky turned a quarter turn shows and lights like a sky whose texels are turned.
///
/// That holds behind the world, in the light from all around, and in its sun's light, which
/// shadows. A turn relights in the frame it's made. The sun is held while it's searched for again.
pub(crate) fn a_turned_sky_shows_and_lights_as_its_image_turned() {
    const SIZE: u32 = 64;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // A sun 61° up toward +X, like `a_skys_sun_lights_once`'s, and a brighter quarter from +Z to
    // -X that isn't a sun. Each texel shows the one `shift` along. A shift of 128 is a quarter turn
    // counterclockwise seen from above, with the sun toward -Z.
    let texel = |shift: u32| {
        move |x: u32, y: u32| {
            let x = (x + shift) % SKY[0];
            if [x, y] == [256, 40] {
                [6260.0; 3]
            } else if x >= 384 {
                [0.4; 3]
            } else {
                [0.1; 3]
            }
        }
    };
    // A floor, a unit plate 2 above its middle, and a ball to its left, lit only by the sky. A
    // directional light gives way to the sun, and the sun shadows as far as it would.
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 24, 48);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let mut draws = Draws::default();
    for (mesh, placed) in [
        (square, facing_up(20.0, Vec3::ZERO)),
        (square, facing_up(1.0, Vec3::new(0.0, 2.0, 0.0))),
        (ball, Mat4::from_translation(Vec3::new(0.0, 0.5, -2.0))),
    ] {
        let draw = MeshDraw::with_material(mesh, white, &stores.materials, &mut stores.shaders);
        draws.push_draw(placed, &draw, 0);
    }
    stores.lights = vec![sun(Vec3::NEG_Y, Some(100.0))];
    // From behind the plate, 15° down toward +X: the floor, the shadows, the ball, and the sky
    // from +X to +Z, the brighter quarter's turned, above the horizon.
    let viewpoint = Viewpoint {
        position: DVec3::new(-6.0, 3.0, 0.0),
        rotation: Quat::from_rotation_y(-FRAC_PI_2) * Quat::from_rotation_x(-0.26),
        projection: Projection::Perspective {
            fov: 1.2,
            near: 0.5,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    // A texel of 1 is 10⁶ cd/m², exposed as `a_skys_sun_lights_once` exposes it.
    let shows = |renderer: &mut Renderer, stores: &mut Stores, frames: u32| {
        for _ in 0..frames {
            let data = RenderData {
                exposure: 2.0e-6,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        frame_pixels(renderer)
    };
    let sky = sky_texture(&mut stores.textures, SKY, texel(128));
    let at = |rotation| SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation,
    };
    // The sun reads back two frames after the sky's prefiltered, and lights from the frame after.
    stores.sky = Some(at(0.0));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let turned = shows(&mut renderer, &mut stores, 6);
    let unturned = sky_pixels(SKY, texel(0));
    let replaced = (stores.textures).replace("sky", sky, SKY, unturned, Texels::Hdr);
    replaced.expect("the sky unturned");
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let before = shows(&mut renderer, &mut stores, 6);
    stores.sky = Some(at(FRAC_PI_2));
    let in_the_turn = shows(&mut renderer, &mut stores, 1);
    let after = shows(&mut renderer, &mut stores, 6);
    let differ = |got: &[u8], want: &[u8]| {
        let [got, want] = [got, want].map(|frame| frame.as_chunks::<4>().0);
        (got.iter().zip(want)).position(|(&got, &want)| !close(got, want))
    };
    assert!(
        differ(&before, &turned).is_some(),
        "the sky unturned shows as its image turned: the view sees nothing a turn moves"
    );
    for (when, frame) in [("in the turn's frame", &in_the_turn), ("after", &after)] {
        if let Some(i) = differ(frame, &turned) {
            let at = [i as u32 % SIZE, i as u32 / SIZE];
            panic!(
                "{when}, the sky turned a quarter shows {:?} at {at:?}, where its image turned \
                 shows {:?}",
                pixel_at(frame, SIZE, at),
                pixel_at(&turned, SIZE, at)
            );
        }
    }
    shut_down(renderer);
}

/// A sky turned every frame from its first lights by its sun, as a sky held still does.
///
/// Each turn prefilters the sky and searches it for its sun again. The search is of the image
/// unturned, so the sun one frame finds holds for the frames after it.
pub(crate) fn a_sky_turned_every_frame_lights_by_its_sun() {
    const SIZE: u32 = 64;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| [(32.0 + 8.0 * x) as u32, (32.0 + 8.0 * z) as u32];
    // `a_skys_sun_lights_once`'s floor, plate and sun, 61° up toward +X, and a directional light
    // another way, which gives way to the sun. The plate shadows the floor about a unit along -X
    // under the sun, and a unit along -Z under the other light.
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let draw = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &draw, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(0.0, 2.0, 0.0)), &draw, 0);
    stores.lights = vec![RenderLight {
        color: Vec3::splat(1.0e6),
        ..sun(Vec3::new(0.0, -2.0, -1.0), Some(100.0))
    }];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // A texel of 1 is 10⁶ cd/m², exposed as `a_skys_sun_lights_once` exposes it.
    let shows = |renderer: &mut Renderer, stores: &mut Stores| {
        let data = RenderData {
            exposure: 2.0e-6,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
    };
    let sky = sky_texture(&mut stores.textures, SKY, |x, y| {
        if [x, y] == [256, 40] {
            [6260.0; 3]
        } else {
            [0.1; 3]
        }
    });
    let turned = |rotation| SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation,
    };
    // A thousandth of a radian a frame from the sky's first frame, while its image uploads. The
    // sun reads back two frames after the sky first shows, and lights from the frame after. The
    // plate's shadow moves about a hundredth of a pixel a frame.
    for turn in 0..16 {
        stores.sky = Some(turned(turn as f32 * 1.0e-3));
        shows(&mut renderer, &mut stores);
    }
    let turning = frame_pixels(&mut renderer);
    for _ in 0..6 {
        shows(&mut renderer, &mut stores);
    }
    let still = frame_pixels(&mut renderer);
    let [from_sun, from_other, open] = [at(-1.1, 0.0), at(0.0, -1.0), at(2.0, 2.0)];
    let pixel = |frame: &[u8], at| pixel_at(frame, SIZE, at);
    assert!(
        pixel(&still, from_sun)[0] + 32 <= pixel(&still, open)[0],
        "held still, the sky's sun casts no shadow: the floor shows {:?} behind the plate, too \
         near the open floor's {:?}",
        pixel(&still, from_sun),
        pixel(&still, open)
    );
    for (name, at) in [("sun's", from_sun), ("other's", from_other), ("open", open)] {
        let [got, want] = [pixel(&turning, at), pixel(&still, at)];
        assert!(
            close(got, want),
            "turned every frame, the sky shows the floor {got:?} at the {name} shadow, where held \
             still it shows {want:?}"
        );
    }
    shut_down(renderer);
}

/// Earth's atmosphere at noon and sunset, against their references.
///
/// The view is from 2 m up, under 120,000 lux outside the air. Noon shows a blue sky, paler low.
/// Sunset shows an orange glow, red dim light and bluer ambient light. Ambient occlusion darkens
/// the atmosphere's light, like an image sky's.
pub(crate) fn atmospheres_match_their_references() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 108;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores {
        atmosphere: Some(Atmosphere::EARTH),
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let sphere = sphere(&mut stores.meshes, 0.5, 24, 48);
    let [gray, red, gold, white] = [
        (Vec4::new(0.5, 0.5, 0.5, 1.0), 0.0, 0.9),
        (Vec4::new(0.8, 0.1, 0.1, 1.0), 0.0, 0.3),
        (Vec4::new(1.0, 0.78, 0.34, 1.0), 1.0, 0.25),
        (Vec4::ONE, 0.0, 1.0),
    ]
    .map(|(color, metal, roughness)| {
        stores.materials.add(&Material {
            base_color: color,
            workflow: metallic(metal, roughness),
            ..Material::default()
        })
    });
    let mut draw = |mesh, material| {
        MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
    };
    let floor = draw(square, gray);
    let plastic = draw(sphere, red);
    let metal = draw(sphere, gold);
    let rough = draw(sphere, white);
    // A wall facing the view, as the square faces +Z.
    let wall = draw(square, white);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20_000.0, Vec3::ZERO), &floor, 0);
    for (x, draw) in [(-1.3, &plastic), (0.0, &metal), (1.3, &rough)] {
        let at = Vec3::new(x, 0.5, -4.0 - x.abs() * 0.5);
        draws.push_draw(Mat4::from_translation(at), draw, 0);
    }
    let tall = Mat4::from_scale_rotation_translation(
        Vec3::new(60.0, 160.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(-150.0, 80.0, -600.0),
    );
    draws.push_draw(tall, &wall, 0);
    let viewport = filling([WIDTH, HEIGHT]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        rotation: Quat::from_rotation_x(0.12),
        projection: Projection::Perspective {
            fov: 1.3,
            near: 0.1,
        },
    };
    let skies = [
        ("atmosphere_noon", toward_sun(1.1, -0.9), 15.0),
        ("atmosphere_sunset", toward_sun(0.03, 0.3), 12.0),
    ];
    for (name, to_sun, ev100) in skies {
        stores.lights = vec![RenderLight {
            color: Vec3::splat(120_000.0),
            ..sun(-to_sun, Some(30.0))
        }];
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            exposure: 1.0 / (1.2 * math::libm::exp2f(ev100)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let plain = frame_pixels(&mut renderer);
        compare(name, WIDTH, HEIGHT, &plain);
        // With ambient occlusion.
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            exposure: 1.0 / (1.2 * math::libm::exp2f(ev100)),
            ambient_occlusion: Some(AmbientOcclusion::default()),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let occluded = frame_pixels(&mut renderer);
        let darker = (plain.iter().zip(&occluded))
            .filter(|(was, now)| now < was)
            .count();
        assert!(
            darker > 100,
            "{name}: ambient occlusion darkened {darker} channels"
        );
    }
    shut_down(renderer);
}

/// The paper's optical depth from `height` m up along zenith cosine `mu`, of Rayleigh, Mie and
/// ozone extinction in millionths per meter, by 20,000 midpoints.
fn optical_depth(height: f32, mu: f32) -> Vec3 {
    let (ground, top) = (6_360_000.0_f64, 6_460_000.0_f64);
    let earth = Atmosphere::EARTH;
    let from = ground + f64::from(height);
    let mu = f64::from(mu);
    // To where the way leaves the atmosphere's top.
    let reach = -from * mu + (from * from * (mu * mu - 1.0) + top * top).sqrt();
    let steps = 20_000;
    let step = reach / f64::from(steps);
    let mut depth = [0.0_f64; 3];
    for i in 0..steps {
        let t = (f64::from(i) + 0.5) * step;
        let radius = (from * from + t * t + 2.0 * from * t * mu).sqrt();
        let up = (radius - ground) / 1000.0;
        let rayleigh = math::libm::exp(-up / 8.0);
        let mie = math::libm::exp(-up / 1.2);
        let ozone = (1.0 - (up - 25.0).abs() / 15.0).clamp(0.0, 1.0);
        for (channel, depth) in depth.iter_mut().enumerate() {
            let haze = f64::from(earth.mie + earth.mie_absorption);
            *depth += (f64::from(earth.rayleigh[channel]) * rayleigh
                + haze * mie
                + f64::from(earth.ozone[channel]) * ozone)
                * 1.0e-6
                * step;
        }
    }
    Vec3::new(depth[0] as f32, depth[1] as f32, depth[2] as f32)
}

/// The sun's disk shows the paper's transmittance, which the GPU's table holds.
///
/// The sun has luminance 1 outside the air. It is seen from 1 km up, 0°, 60° and 85° from the
/// zenith.
pub(crate) fn the_suns_disk_shows_the_transmittance() {
    const SIZE: u32 = 4;
    let mut renderer = renderer(SIZE, SIZE);
    let earth = Atmosphere::EARTH;
    let mut stores = Stores {
        atmosphere: Some(earth),
        ..Stores::default()
    };
    let half = earth.sun_size / 2.0;
    let solid_angle = 2.0 * PI * (1.0 - math::libm::cosf(half));
    let draws = Draws::default();
    let viewport = filling([SIZE, SIZE]);
    for zenith in [0.0_f32, 60.0, 85.0] {
        let to_sun = toward_sun(FRAC_PI_2 - math::to_radians(zenith), 0.0);
        stores.lights = vec![RenderLight {
            color: Vec3::splat(solid_angle),
            ..sun(-to_sun, None)
        }];
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 1000.0, 0.0),
            rotation: Quat::from_rotation_arc(Vec3::NEG_Z, to_sun),
            projection: Projection::Perspective {
                fov: half / 2.0,
                near: 0.5,
            },
        };
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let depth = optical_depth(1000.0, to_sun.y);
        let through = [depth.x, depth.y, depth.z].map(|depth| math::libm::expf(-depth));
        let got = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        let [r, g, b] = through.map(encoded);
        let near = (got.iter().zip([r, g, b, 255])).all(|(&got, want)| got.abs_diff(want) <= 2);
        assert!(
            near,
            "{zenith}° from the zenith, the sun's disk shows {got:?}, not the transmittance \
             {through:?} encoded, {:?}",
            [r, g, b]
        );
    }
    shut_down(renderer);
}

/// Integrates a level way from 2 m up, `far` m through the paper's atmosphere.
///
/// It sums 20,000 midpoints in doubles, and returns:
///
/// - the mean transmittance;
/// - single scattering from a zenith sun of 1;
/// - the ground's light, of its albedo, from half of every way round, at any phase.
fn level_way(far: f32) -> (f32, Vec3, Vec3) {
    let (ground, earth) = (6_360_000.0_f64, Atmosphere::EARTH);
    let from = ground + 2.0;
    let steps = 20_000;
    let step = f64::from(far) / f64::from(steps);
    let down = optical_depth(2.0, 1.0);
    let anisotropy = f64::from(earth.mie_anisotropy);
    let albedo = f64::from(earth.ground_albedo.x);
    let rayleigh_phase = 3.0 / (16.0 * std::f64::consts::PI);
    let mie_phase = (1.0 - anisotropy * anisotropy)
        / (4.0 * std::f64::consts::PI * math::libm::pow(1.0 + anisotropy * anisotropy, 1.5));
    let mut depth = [0.0_f64; 3];
    let (mut from_sun, mut from_ground) = ([0.0_f64; 3], [0.0_f64; 3]);
    for i in 0..steps {
        let t = (f64::from(i) + 0.5) * step;
        let up = ((from * from + t * t).sqrt() - ground) / 1000.0;
        let rayleigh = math::libm::exp(-up / 8.0);
        let mie = math::libm::exp(-up / 1.2);
        let ozone = (1.0 - (up - 25.0).abs() / 15.0).clamp(0.0, 1.0);
        for channel in 0..3 {
            let haze = f64::from(earth.mie + earth.mie_absorption);
            let extinction = (f64::from(earth.rayleigh[channel]) * rayleigh
                + haze * mie
                + f64::from(earth.ozone[channel]) * ozone)
                * 1.0e-6;
            let through = math::libm::exp(-depth[channel] - extinction * step / 2.0);
            let sunlit = math::libm::exp(-f64::from(down[channel]));
            let (rayleigh, mie) = (
                f64::from(earth.rayleigh[channel]) * 1.0e-6 * rayleigh,
                f64::from(earth.mie) * 1.0e-6 * mie,
            );
            let phased = rayleigh * rayleigh_phase + mie * mie_phase;
            // From below, half of every way round, whatever the phase function.
            let ground = albedo / std::f64::consts::PI * sunlit * 0.5 * (rayleigh + mie);
            from_sun[channel] += through * phased * sunlit * step;
            from_ground[channel] += through * ground * step;
            depth[channel] += extinction * step;
        }
    }
    let mean = depth
        .iter()
        .map(|depth| math::libm::exp(-depth))
        .sum::<f64>()
        / 3.0;
    let light = |light: [f64; 3]| Vec3::from_array(light.map(|light| light as f32));
    (mean as f32, light(from_sun), light(from_ground))
}

/// The haze dims and lights walls 5 and 20 km off, seen from 2 m up.
///
/// - An emissive wall under a set sun shows the paper's mean transmittance within 8%. A white
///   particle there, unlit, shows as the wall does.
/// - A black wall under a zenith sun shows in-scattering that is bluer and brighter farther. The
///   in-scattering is above single scattering, but within a tenth past single scattering plus the
///   ground's light, as the paper's multiple scattering holds it.
pub(crate) fn the_haze_dims_and_lights_what_is_far() {
    const SIZE: u32 = 4;
    const SUN: f32 = 120_000.0;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores {
        atmosphere: Some(Atmosphere::EARTH),
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let [glowing, black] = [
        Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(0.0, 1.0),
            emissive: Vec3::ONE,
            ..Material::default()
        },
        // A black metal reflects nothing either way.
        Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(1.0, 1.0),
            ..Material::default()
        },
    ]
    .map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let white = (stores.textures)
        .add("white", [1, 1], &[0xFF; 4], Mipmaps::None)
        .expect("a texture");
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: 0.05,
            near: 0.5,
        },
    };
    // `far` off, `wall`, or a particle in its place.
    let mut shows = |stores: &mut Stores, wall: Option<&MeshDraw>, far: f32, exposure: f32| {
        let mut draws = Draws::default();
        let middle = Vec3::new(0.0, 2.0, -far);
        if let Some(wall) = wall {
            let across = Vec3::new(far, far, 1.0);
            let placed = Mat4::from_scale_rotation_translation(across, Quat::IDENTITY, middle);
            draws.push_draw(placed, wall, 0);
        } else {
            let at = Mat4::from_translation(middle);
            draws.push_particles(Particles {
                id: 1,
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
                    size: [0.1 * far; 2],
                    color: [Vec4::ONE; 2],
                    texture: Some(white),
                    cells: [1, 1],
                    additive: false,
                    lit: false,
                    stretch: 0.0,
                    softness: 0.0,
                },
            });
        }
        settle(&mut renderer, stores, viewport, viewpoint, &draws);
        let data = RenderData {
            exposure,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixel = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        Vec3::from_array([pixel[0], pixel[1], pixel[2]].map(decoded))
    };
    let mut lights = Vec::new();
    for far in [5000.0, 20_000.0] {
        let (through, from_sun, from_ground) = level_way(far);
        stores.lights = vec![RenderLight {
            color: Vec3::splat(SUN),
            ..sun(-toward_sun(-0.5, 0.0), None)
        }];
        let shown = shows(&mut stores, Some(&glowing), far, 1.0);
        let mean = shown.element_sum() / 3.0;
        assert!(
            (mean / through - 1.0).abs() < 0.08,
            "{far} m off, the glowing wall shows {shown}, not the transmittance {through}"
        );
        let puff = shows(&mut stores, None, far, 1.0);
        assert!(
            (puff - shown).abs().max_element() < 0.01,
            "{far} m off, a white particle shows {puff}, and a wall as bright {shown}"
        );
        stores.lights = vec![RenderLight {
            color: Vec3::splat(SUN),
            ..sun(Vec3::NEG_Y, None)
        }];
        // Exposed to show the light scattered once from the sun and the ground at a half.
        let most = from_sun + from_ground;
        let exposure = 0.5 / (most.max_element() * SUN);
        let scattered = shows(&mut stores, Some(&black), far, exposure) / (exposure * SUN);
        assert!(
            scattered.cmpge(from_sun).all() && scattered.cmple(1.1 * most).all(),
            "{far} m off, the black wall shows {scattered} of the light scattered toward it, not \
             between the light scattered once from the sun, {from_sun}, and that and the sunlit \
             ground's, {most}"
        );
        assert!(
            scattered.z > scattered.y && scattered.y > scattered.x,
            "{scattered}"
        );
        lights.push(scattered);
    }
    assert!(lights[1].cmpgt(lights[0]).all(), "{lights:?}");
    shut_down(renderer);
}

/// A floor lit only by the sky dims evenly as the sun sinks below the horizon.
///
/// The sun sinks 0.5° to 4.5° below the horizon, 0.05° a frame (`atmosphere.ron`'s at 60 fps).
/// Each frame's fall is within 6% of the last's, allowing for 8-bit steps and the multiple
/// scattering table's texels. Prefiltering too seldom stepped tens of percent.
pub(crate) fn the_skys_light_falls_smoothly_through_dusk() {
    const SIZE: u32 = 4;
    const STEPS: u32 = 80;
    const STEP: f32 = 0.05;
    // What each frame's exposure is for, where the 8-bit image's steps are finest, relatively.
    const SHOWN: f32 = 0.8;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores {
        atmosphere: Some(Atmosphere::EARTH),
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 3.0, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: 0.2,
            near: 0.1,
        },
    };
    let at = |stores: &mut Stores, elevation: f32| {
        let to_sun = toward_sun(math::to_radians(elevation), 0.0);
        stores.lights = vec![RenderLight {
            color: Vec3::splat(120_000.0),
            ..sun(-to_sun, None)
        }];
    };
    at(&mut stores, -0.5);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut exposure = 1.0e-3;
    let mut lights = Vec::new();
    for step in 0..=STEPS {
        let elevation = -0.5 - STEP * step as f32;
        at(&mut stores, elevation);
        // The first exposed afresh until it shows.
        let tries = if step == 0 { 6 } else { 1 };
        let mut shown = 0.0;
        for _ in 0..tries {
            let data = RenderData {
                exposure,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            let pixel = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
            shown = decoded(pixel[1]);
            if tries > 1 {
                exposure *= SHOWN / shown.clamp(1.0e-3, 1.0);
            }
        }
        assert!(
            (0.3..0.99).contains(&shown),
            "at {elevation}°, the floor shows {shown}, out of the range its exposure was for"
        );
        lights.push(shown / exposure);
        exposure *= SHOWN / shown;
    }
    let falls: Vec<f32> = (lights.windows(2))
        .map(|pair| math::libm::logf(pair[1] / pair[0]))
        .collect();
    for (i, pair) in falls.windows(2).enumerate() {
        let elevation = -0.5 - STEP * (i + 2) as f32;
        assert!(
            (pair[1] - pair[0]).abs() < 0.06,
            "at {elevation}°, the floor's light fell by {:.1}% where the frame before it fell by \
             {:.1}%: it stepped",
            100.0 * (1.0 - math::libm::expf(pair[1])),
            100.0 * (1.0 - math::libm::expf(pair[0]))
        );
    }
    shut_down(renderer);
}

/// An image sky draws byte for byte as before an atmosphere took its place and left.
///
/// Its light is prefiltered again, and the sun is undimmed.
pub(crate) fn an_image_sky_renders_as_it_did_before_an_atmosphere() {
    const SIZE: u32 = 32;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, y| {
        if y < 16 {
            [0.4, 0.6, 1.0]
        } else {
            [0.15, 0.1, 0.05]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 8000.0,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        color: Vec3::splat(100_000.0),
        ..sun(Vec3::new(1.0, -1.0, -1.0), Some(20.0))
    }];
    let sphere = sphere(&mut stores.meshes, 0.6, 16, 32);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let ball = MeshDraw::with_material(sphere, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(Mat4::IDENTITY, &ball, 0);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.5, 3.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let frame = |renderer: &mut Renderer, stores: &mut Stores| {
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            exposure: 1.0 / (1.2 * math::libm::exp2f(15.0)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
        frame_pixels(renderer)
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let before = frame(&mut renderer, &mut stores);
    stores.atmosphere = Some(Atmosphere::EARTH);
    frame(&mut renderer, &mut stores);
    let aired = frame(&mut renderer, &mut stores);
    assert_ne!(aired, before, "the atmosphere shows nothing of its own");
    stores.atmosphere = None;
    frame(&mut renderer, &mut stores);
    let after = frame(&mut renderer, &mut stores);
    assert!(
        after == before,
        "the image sky's frame differs after the atmosphere gave it back"
    );
    shut_down(renderer);
}

/// Coarse smooth spheres pass the white-furnace test without black rims or Fresnel blowup.
///
/// Four `12×8` coarse smooth spheres (white metal at roughness 0.05 and 0.5, white smooth
/// dielectric at roughness 0.05, and white matte Lambertian at roughness 1.0) sit under a uniform
/// white sky of 1. Every covered pixel, including the outermost silhouette ring, stays within
/// `[0.85, 1.03]` luminance.
pub(crate) fn coarse_smooth_spheres_pass_the_white_furnace() {
    const SIDE: u32 = 64;
    const SPHERES: u32 = 4;
    const WIDTH: u32 = SIDE * SPHERES;
    let mut renderer = renderer(WIDTH, SIDE);
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    // Coarse 12-segment by 8-ring smooth sphere whose facets turn sharply from vertex normals at
    // the silhouette.
    let ball = sphere(&mut stores.meshes, 0.45, 8, 12);
    let white = Material {
        base_color: Vec4::ONE,
        ..Material::default()
    };
    let cases = [
        (
            "white metal r=0.05",
            Material {
                workflow: metallic(1.0, 0.05),
                ..white
            },
        ),
        (
            "white metal r=0.5",
            Material {
                workflow: metallic(1.0, 0.5),
                ..white
            },
        ),
        (
            "white smooth dielectric r=0.05",
            Material {
                workflow: metallic(0.0, 0.05),
                ..white
            },
        ),
        (
            "white matte r=1.0",
            Material {
                workflow: metallic(0.0, 1.0),
                specular: 0.0,
                ..white
            },
        ),
    ];
    let tilt = Mat4::from_rotation_x(0.35) * Mat4::from_rotation_y(0.25);
    let mut draws = Draws::default();
    for (i, (_, material)) in cases.iter().enumerate() {
        let material = stores.materials.add(material);
        let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        let x = (i as f32 - (SPHERES - 1) as f32 * 0.5) * 1.55;
        draws.push_draw(
            Mat4::from_translation(Vec3::new(x, 0.0, 0.0)) * tilt,
            &draw,
            0,
        );
    }
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 6.0),
        projection: Projection::Perspective {
            fov: PI / 12.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([WIDTH, SIDE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            ..stores.data(viewport, viewpoint, &draws)
        },
    );
    let lit = light_read(&renderer);
    // Base-color channel draws no sky, giving the exact per-pixel coverage mask of all four
    // spheres including every silhouette pixel.
    render_without_ui(
        &mut renderer,
        RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            view_mode: Some(ViewMode::Shading(Channel::BaseColor)),
            ..stores.data(viewport, viewpoint, &draws)
        },
    );
    let mask = light_read(&renderer);
    for (i, (label, _)) in cases.iter().enumerate() {
        let x0 = i as u32 * SIDE;
        let x1 = x0 + SIDE;
        let mut covered = 0usize;
        let mut min_lum = f32::INFINITY;
        let mut max_lum = f32::NEG_INFINITY;
        let mut worst_low = [0u32; 2];
        let mut worst_high = [0u32; 2];
        for y in 0..SIDE {
            for x in x0..x1 {
                let idx = (y * WIDTH + x) as usize;
                if mask[idx].x <= 0.5 {
                    continue;
                }
                covered += 1;
                let color = lit[idx];
                assert!(
                    color.is_finite(),
                    "{label} at [{x}, {y}]: non-finite radiance {color}"
                );
                let lum = luminance(color);
                if lum < min_lum {
                    min_lum = lum;
                    worst_low = [x, y];
                }
                if lum > max_lum {
                    max_lum = lum;
                    worst_high = [x, y];
                }
            }
        }
        assert!(
            covered >= 400,
            "{label}: expected at least 400 covered sphere pixels, got {covered}"
        );
        assert!(
            min_lum >= 0.85 && max_lum <= 1.03,
            "{label}: covered sphere pixels ({covered}) strayed outside [0.85, 1.03]: \
             min={min_lum:.4} at {worst_low:?}, max={max_lum:.4} at {worst_high:?}"
        );
    }
    shut_down(renderer);
}

/// A rotated image sky matches a pre-rotated sky image across metallic/rough spheres, height fog,
/// and solid glass refraction, reusing its unturned cubes across turns.
pub(crate) fn rotated_sky_matches_prerotated_across_spheres_fog_and_refraction() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 64;
    const SKY: [u32; 2] = [256, 128];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // Four distinct colored quadrants above a dark brown ground, no sun (contrast < 100), so any
    // unrotated cube lookup in diffuse, specular, fog or refraction stands out clearly.
    let texel = |shift: u32| {
        move |x: u32, y: u32| {
            let x = (x + shift) % SKY[0];
            if y >= SKY[1] / 2 {
                [0.12, 0.08, 0.05]
            } else {
                match x / (SKY[0] / 4) {
                    0 => [0.9, 0.15, 0.15],
                    1 => [0.15, 0.9, 0.2],
                    2 => [0.15, 0.25, 0.95],
                    _ => [0.9, 0.85, 0.15],
                }
            }
        }
    };
    let ball = sphere(&mut stores.meshes, 0.45, 24, 48);
    let materials = [
        Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.08),
            ..Material::default()
        },
        Material {
            base_color: Vec4::ONE,
            workflow: metallic(1.0, 0.55),
            ..Material::default()
        },
        Material {
            base_color: Vec4::ONE,
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        },
        Material {
            base_color: Vec4::new(0.95, 0.98, 1.0, 1.0),
            workflow: metallic(0.0, 0.05),
            transmission: 0.9,
            volume: Some(Volume {
                attenuation_color: Vec3::ONE,
                attenuation_distance: f32::INFINITY,
            }),
            ..Material::default()
        },
    ];
    let mut draws = Draws::default();
    for (i, material) in materials.iter().enumerate() {
        let material = stores.materials.add(material);
        let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        let x = (i as f32 - 1.5) * 1.15;
        draws.push_draw(Mat4::from_translation(Vec3::new(x, 0.0, 0.0)), &draw, 0);
    }
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.2, 5.5),
        projection: Projection::Perspective {
            fov: 0.65,
            near: 0.2,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let fog = Some(Fog {
        density: 0.08,
        falloff: 0.05,
        height: 1.0,
        opacity: 0.6,
        color: Vec3::ONE,
        volume: 0.0,
        ..Fog::default()
    });
    let show = |renderer: &mut Renderer, stores: &mut Stores| {
        let data = RenderData {
            fog,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
        frame_pixels(renderer)
    };
    // Pre-rotated by a quarter turn (shift = SKY[0] / 4) with rotation 0.
    let sky = sky_texture(&mut stores.textures, SKY, texel(SKY[0] / 4));
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let prerotated = show(&mut renderer, &mut stores);

    // Replace with the unturned image, render at 0, then rotate by FRAC_PI_2, PI, and back to 0.
    let unturned_bytes = sky_pixels(SKY, texel(0));
    stores
        .textures
        .replace("sky", sky, SKY, unturned_bytes, Texels::Hdr)
        .expect("unturned sky");
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let at_zero = show(&mut renderer, &mut stores);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: FRAC_PI_2,
    });
    let rotated = show(&mut renderer, &mut stores);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: PI,
    });
    let _at_pi = show(&mut renderer, &mut stores);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let back_to_zero = show(&mut renderer, &mut stores);

    assert_ne!(
        at_zero, prerotated,
        "unturned sky matched pre-rotated sky: test scene didn't observe rotation"
    );
    assert_eq!(
        back_to_zero, at_zero,
        "rotating away and back to 0 changed the image"
    );
    let max_diff = rotated
        .as_chunks::<4>()
        .0
        .iter()
        .zip(prerotated.as_chunks::<4>().0.iter())
        .enumerate()
        .map(|(idx, (got, want))| {
            let diff = got
                .iter()
                .zip(want)
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            (diff, idx, got, want)
        })
        .max_by_key(|&(diff, ..)| diff)
        .expect("non-empty frame");
    assert!(
        max_diff.0 <= 2,
        "rotated sky differed from pre-rotated sky by {} at [{}, {}]: got {:?}, want {:?}",
        max_diff.0,
        max_diff.1 as u32 % WIDTH,
        max_diff.1 as u32 / WIDTH,
        max_diff.2,
        max_diff.3
    );
    shut_down(renderer);
}

/// Transitioning sky -> None -> sky cleanly releases prefiltered sky images and rebuilds identical
/// lighting while keeping the BRDF table and producing zero validation errors.
pub(crate) fn sky_none_sky_transition_releases_and_rebuilds_cleanly() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [128, 64], |x, y| {
        if y < 32 {
            let t = x as f32 / 128.0;
            [0.3 + 0.5 * t, 0.55, 0.9 - 0.4 * t]
        } else {
            [0.14, 0.1, 0.06]
        }
    });
    let ball = sphere(&mut stores.meshes, 0.6, 16, 32);
    let material = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.8, 0.25),
        ..Material::default()
    });
    let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(Mat4::IDENTITY, &draw, 0);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.2, 3.0),
        projection: Projection::Perspective {
            fov: 0.9,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let sky_image = SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.4,
    };
    stores.sky = Some(sky_image);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let before = frame_pixels(&mut renderer);

    stores.sky = None;
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let without = frame_pixels(&mut renderer);
    assert_ne!(without, before, "dropping the sky should change the frame");

    stores.sky = Some(sky_image);
    for _ in 0..2 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let after = frame_pixels(&mut renderer);
    assert_eq!(
        after, before,
        "rebuilding the sky after None differed from before"
    );
    shut_down(renderer);
}

/// Multi-workgroup sun search handles tiny (<256 texels) skies as well as larger skies whose sun
/// sits on the ±pi seam or near the pole.
pub(crate) fn multi_wg_sun_search_handles_tiny_seam_and_pole_skies() {
    const SIZE: u32 = 64;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewport = filling([SIZE, SIZE]);
    let square = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let draw = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    // Floor at y=0 and shadow-casting plate at y=4 (above the camera at y=3, so even a nearly
    // overhead pole sun casts a shadow visible right at the center of the floor).
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &draw, 0);
    draws.push_draw(facing_up(1.5, Vec3::new(0.0, 4.0, 0.0)), &draw, 0);
    let tilt = -math::libm::atan2f(3.0, 4.0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 3.0, 3.5),
        rotation: Quat::from_rotation_x(tilt),
        projection: Projection::Perspective {
            fov: 1.1,
            near: 0.2,
        },
    };
    let project = |p: Vec3| {
        let clip = viewpoint.view_projection(1.0).project_point3(p);
        [
            ((clip.x * 0.5 + 0.5) * SIZE as f32) as u32,
            ((clip.y * 0.5 + 0.5) * SIZE as f32) as u32,
        ]
    };
    let open = project(Vec3::new(-2.0, 0.0, 0.5));

    // 1. Tiny sky (12x6 = 72 texels < 256, 1 scan workgroup): renders cleanly with finite light.
    let tiny = sky_texture(&mut stores.textures, [12, 6], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: tiny,
        luminance: 1.0,
        rotation: 0.0,
    });
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let tiny_open = pixel_at(&frame_pixels(&mut renderer), SIZE, open);
    assert!(
        close(tiny_open, [encoded(0.5), encoded(0.5), encoded(0.5), 255]),
        "tiny sky floor showed {tiny_open:?}, expected ~0.5 encoded"
    );

    // 2. Seam (column 0) and pole (row 4) suns on a 512x256 sky (256 scan workgroups).
    let (sin, cos) = (math::libm::sinf, math::libm::cosf);
    let luminance = 1.0e6;
    let sky = sky_texture(&mut stores.textures, SKY, |_, _| [0.1; 3]);
    let floor_shows = |renderer: &mut Renderer, stores: &mut Stores| {
        settle(renderer, stores, viewport, viewpoint, &draws);
        for _ in 0..6 {
            let data = RenderData {
                exposure: 2.0e-6,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        frame_pixels(renderer)
    };
    let from_other = project(Vec3::new(0.0, 0.0, -2.0));
    let cases = [
        // Sun at x=0 (wrap across ±pi seam), y=32 (23° from zenith): shadow falls near (+1.7, 0).
        (
            "seam",
            [0_u32, 32_u32],
            8192.0_f32,
            Vec3::new(1.7, 0.0, 0.0),
        ),
        // Sun at x=256, y=4 (3.2° from zenith, pole fallback): shadow falls over (0, 0, 0).
        (
            "pole",
            [256_u32, 4_u32],
            49_152.0_f32,
            Vec3::new(-0.1, 0.0, 0.0),
        ),
    ];
    for (name, sun_xy, sun_val, shadow_world) in cases {
        let from_sun = project(shadow_world);
        let across = ((sun_xy[0] as f32 + 0.5) / SKY[0] as f32 - 0.5) * 2.0 * PI;
        let down = (sun_xy[1] as f32 + 0.5) / SKY[1] as f32 * PI;
        let to_sun = Vec3::new(cos(across) * sin(down), cos(down), sin(across) * sin(down));
        let solid_angle = 2.0 * PI * PI / (SKY[0] * SKY[1]) as f32 * sin(down);
        let analytic = RenderLight {
            color: Vec3::splat((sun_val - 0.1) * solid_angle * luminance),
            ..sun(-to_sun, Some(100.0))
        };
        let other = RenderLight {
            color: analytic.color * 2.0,
            ..sun(Vec3::new(0.0, -2.0, -1.0), Some(100.0))
        };
        let with = sky_pixels(SKY, |x, y| {
            if [x, y] == sun_xy {
                [sun_val; 3]
            } else {
                [0.1; 3]
            }
        });
        stores
            .textures
            .replace("sky", sky, SKY, with, Texels::Hdr)
            .expect("sky with sun");
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance,
            rotation: 0.0,
        });
        stores.lights = vec![other];
        let found_frame = floor_shows(&mut renderer, &mut stores);

        let without = sky_pixels(SKY, |_, _| [0.1; 3]);
        stores
            .textures
            .replace("sky", sky, SKY, without, Texels::Hdr)
            .expect("sky without sun");
        stores.lights = vec![analytic];
        let expected_frame = floor_shows(&mut renderer, &mut stores);

        let pixel = |frame: &[u8], pos| pixel_at(frame, SIZE, pos);
        assert!(
            pixel(&expected_frame, from_sun)[0] + 32 <= pixel(&expected_frame, open)[0],
            "{name}: analytic shadow {:?} too close to open floor {:?}",
            pixel(&expected_frame, from_sun),
            pixel(&expected_frame, open)
        );
        for (spot, pos) in [("sun's", from_sun), ("other's", from_other), ("open", open)] {
            let [got, want] = [pixel(&found_frame, pos), pixel(&expected_frame, pos)];
            assert!(
                close(got, want),
                "{name}: at {spot} shadow, got {got:?}, want {want:?}"
            );
        }
    }
    shut_down(renderer);
}

/// A cluster overlapping 210 point lights keeps the brightest 128 deterministically.
///
/// Places 200 dim blue lights before 10 bright red lights at the same position above a white floor.
/// The top-128 priority reduction keeps all 10 bright red lights plus 118 dim blue lights (capping
/// the remaining 82 dim lights) and renders identical pixels across repeated frames.
pub(crate) fn cluster_cap_keeps_brightest_lights_deterministically() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);

    let mut lights = Vec::with_capacity(210);
    for _ in 0..200 {
        lights.push(RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::new(0.0, 1.0, 0.0),
            direction: Vec3::NEG_Y,
            color: Vec3::new(0.0, 0.0, 0.01),
            range: Some(8.0),
            shadow_distance: None,
            size: 0.0,
        });
    }
    for _ in 0..10 {
        lights.push(RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::new(0.0, 1.0, 0.0),
            direction: Vec3::NEG_Y,
            color: Vec3::new(2.0, 0.0, 0.0),
            range: Some(8.0),
            shadow_distance: None,
            size: 0.0,
        });
    }
    stores.lights = lights;

    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 4.0, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: FRAC_PI_2,
            near: 0.5,
        },
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut render_once = |renderer: &mut Renderer| {
        let data = RenderData {
            exposure: 0.1,
            tonemapper: Tonemapper::None,
            antialiasing: Antialiasing::None,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
        frame_pixels(renderer)
    };
    let first = render_once(&mut renderer);
    let second = render_once(&mut renderer);
    assert_eq!(
        first, second,
        "clustered top-128 light selection must be bit-identical across frames"
    );

    let center = pixel_at(&first, SIZE, [SIZE / 2, SIZE / 2]);
    let red = decoded(center[0]);
    let blue = decoded(center[2]);
    assert!(
        red > 0.50,
        "expected bright red lights to survive top-128 cap, got center={center:?} (linear r={red})"
    );
    assert_eq!(
        center[1], 0,
        "green channel should be zero, got center={center:?}"
    );
    assert!(
        blue > 0.02 && blue < 0.05,
        "expected 118 capped dim blue lights (~0.037 linear), got center={center:?} (linear b={blue})"
    );
    shut_down(renderer);
}

/// An image sky's sun lights and casts shadows on its very first showing frame.
///
/// With CPU sun detection at load, a disagreeing directional light gives way to the image sky's
/// sun immediately on frame 1 after the sky texture finishes streaming, matching frame 6.
pub(crate) fn image_sky_sun_lights_on_its_first_showing_frame() {
    const SIZE: u32 = 64;
    const SKY: [u32; 2] = [512, 256];
    const SUN: [u32; 2] = [256, 40];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    let at = |x: f32, z: f32| [(32.0 + 8.0 * x) as u32, (32.0 + 8.0 * z) as u32];
    let [from_sun, from_other, open] = [at(-1.1, 0.0), at(0.0, -1.0), at(2.0, 2.0)];

    // Floor and shadow-casting plate, settled before the sky texture is added so only the sky
    // streams during the sky-load loop below.
    let square = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let draw = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &draw, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(0.0, 2.0, 0.0)), &draw, 0);

    // Disagreeing directional light casting shadows along -Z (at `from_other`), whereas the sky's
    // sun casts shadows along -X (at `from_sun`).
    stores.lights = vec![RenderLight {
        color: Vec3::splat(1.0e6),
        ..sun(Vec3::new(0.0, -2.0, -1.0), Some(100.0))
    }];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

    let sky = sky_texture(&mut stores.textures, SKY, |x, y| {
        if [x, y] == SUN { [6260.0; 3] } else { [0.1; 3] }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation: 0.0,
    });

    let render_exposed = |renderer: &mut Renderer, stores: &mut Stores| {
        let data = RenderData {
            exposure: 2.0e-6,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
    };

    // Wait only until the sky texture finishes streaming (its `finish_texture` runs during upload
    // after `ready()`, so the final streaming frame still hasn't shown the sky).
    let mut settled = false;
    for _ in 0..200 {
        render_exposed(&mut renderer, &mut stores);
        if renderer.streaming().is_empty() {
            settled = true;
            break;
        }
    }
    assert!(settled, "sky texture still streaming after 200 frames");
    let pixel = |frame: &[u8], pos| pixel_at(frame, SIZE, pos);
    let before_showing = frame_pixels(&mut renderer);
    assert!(
        pixel(&before_showing, from_other)[0] + 32 <= pixel(&before_showing, open)[0],
        "expected the disagreeing light to still cast its shadow before the sky shows: \
         other={:?}, open={:?}",
        pixel(&before_showing, from_other),
        pixel(&before_showing, open)
    );

    // Frame 1 showing the image sky: sun must light and cast shadows immediately with zero shadow
    // from the disagreeing directional light.
    render_exposed(&mut renderer, &mut stores);
    let first_showing = frame_pixels(&mut renderer);
    assert!(
        pixel(&first_showing, from_sun)[0] + 32 <= pixel(&first_showing, open)[0],
        "image sky sun cast no shadow on its first showing frame: sun={:?}, open={:?}",
        pixel(&first_showing, from_sun),
        pixel(&first_showing, open)
    );
    assert!(
        close(
            pixel(&first_showing, from_other),
            pixel(&first_showing, open)
        ),
        "disagreeing directional light still cast a shadow on the image sky's first showing \
         frame: other={:?}, open={:?}",
        pixel(&first_showing, from_other),
        pixel(&first_showing, open)
    );

    // Frame 6 showing the image sky must match frame 1 identically.
    for _ in 0..5 {
        render_exposed(&mut renderer, &mut stores);
    }
    let sixth_showing = frame_pixels(&mut renderer);
    assert_eq!(
        first_showing, sixth_showing,
        "first showing frame of the image sky differed from its sixth showing frame"
    );
    shut_down(renderer);
}
