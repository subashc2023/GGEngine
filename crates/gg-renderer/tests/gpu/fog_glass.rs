//! GPU tests for volumetric and height fog, raster glass, and path-traced glass and blends.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::PI;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_gpu::harness;
use gg_renderer::{
    AlphaMode, AmbientOcclusion, Antialiasing, Births, BounceLight, Bursts, Circle, Clearcoat,
    Draws, Emission, EmitterShape, Fog, Glyph, Map, Material, Mesh, MeshDraw, Meshes, Mipmaps,
    ModelVertex, PackedVertex, Particles, Projection, Reflections, RenderData, RenderLight,
    RenderLightKind, Renderer, Sampled, Settings, Sheen, SkyImage, Sprite, TRACED_BOUNCES, Texels,
    Texture, Tonemapper, Translucency, Viewpoint, Viewport, Volume, Workflow,
};

use crate::cycles::{Finish, draw_triangles, flat};
use crate::path_tracing::{
    fresnel_dielectric, graded_sky, over_and_beside, sheen_albedo, slab_passes, slab_reflects,
    square_over_a_floor,
};
use crate::support::*;

/// The raster's glass checked against paths traced: a smooth pane of color C and transmission 0.8,
/// double-sided, 1 above an unlit floor, under the graded sky, which lights the pane's own diffuse
/// and reflection. Seen straight down, then 60 degrees from it, then blending at alpha 0.5 straight
/// down, then in the scene straight down, as a world's glass is, without fog and in fog of opacity
/// 0. That fog changes no pixel, but glass then draws in the fog's pass for what blends. Through the
/// pane, the raster's mean light is within 2% each channel of 256 paths', and beside it within 1%.
/// Drawn opaque, the pane would show its own light alone.
pub(crate) fn the_rasters_glass_matches_paths_traced() {
    const SIZE: u32 = 64;
    let floor = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        unlit: true,
        ..Material::default()
    };
    let pane = Material {
        base_color: Vec4::new(0.9, 0.8, 0.7, 1.0),
        workflow: metallic(0.0, 0.0),
        double_sided: true,
        transmission: 0.8,
        ..Material::default()
    };
    let blending = Material {
        base_color: Vec4::new(0.9, 0.8, 0.7, 0.5),
        alpha: AlphaMode::Blend,
        ..pane
    };
    // 60 degrees from straight down, toward -Z, at the pane's middle from 6 away. The pane spans
    // the view's middle half across and quarter down.
    let way = Vec3::new(0.0, -0.5, -math::libm::cosf(PI / 6.0));
    let tilted = Viewpoint {
        position: (Vec3::new(-1.0, 1.0, 0.0) - 6.0 * way).as_dvec3(),
        rotation: Quat::from_rotation_x(-PI / 6.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 20.0,
        },
    };
    let down = looking_down(Vec3::new(0.0, 3.0, 0.0), 4.0, 10.0);
    // Each case: its pane, its view, whether the pane is in the scene, its fog, and the pixels
    // through the pane and beside it, each a center and how far round it.
    let middles = [([16, 32], 8), ([48, 32], 8)];
    let clear = Some(Fog {
        density: 0.5,
        opacity: 0.0,
        ..Fog::default()
    });
    let cases = [
        ("straight down", pane, down, false, None, middles),
        (
            "60 degrees from it",
            pane,
            tilted,
            false,
            None,
            [([32, 32], 5), ([58, 32], 4)],
        ),
        (
            "blending at alpha 0.5",
            blending,
            down,
            false,
            None,
            middles,
        ),
        ("in the scene", pane, down, true, None, middles),
        (
            "in the scene, in clear fog",
            pane,
            down,
            true,
            clear,
            middles,
        ),
    ];
    for (name, pane, viewpoint, in_scene, fog, [through, beside]) in cases {
        let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
            return;
        };
        let mut stores = Stores::default();
        stores.sky = Some(graded_sky(&mut stores.textures));
        let draws = if in_scene {
            let square = model_square(&mut stores.meshes);
            let [floor, pane] = [&floor, &pane].map(|material| {
                let material = stores.materials.add(material);
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
            });
            let mut draws = Draws::default();
            draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
            draws.draw_scene();
            stores
                .scene
                .set(0, facing_up(2.0, Vec3::new(-1.0, 1.0, 0.0)), &pane, 1);
            draws
        } else {
            square_over_a_floor(&mut stores, &floor, &pane)
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, RenderData { fog, ..data });
        let raster = frame_pixels(&mut renderer);
        let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 256);
        let places = [
            (through, 0.02, "through the pane"),
            (beside, 0.01, "beside it"),
        ];
        for ((center, half), bound, place) in places {
            let [raster, traced] =
                [&raster, &traced].map(|frame| linear_mean(frame, SIZE, center, half));
            let off = (raster / traced - 1.0).abs().max_element();
            assert!(
                off < bound,
                "{name}, {place}: raster {raster}, traced {traced}: {off:.4} off"
            );
        }
    }
}

/// A square floor `side` across at y = 0, facing up, double-sided, its vertex colors rising from 0
/// to 1 in red from -X to +X, and in green from -Z to +Z, blue a quarter. So its light where it's
/// unlit tells where it is.
fn ramped_floor(meshes: &mut Meshes, side: f32) -> Mesh<PackedVertex> {
    let half = side / 2.0;
    let corner = |x: f32, z: f32| ModelVertex {
        position: Vec3::new(x * half, 0.0, z * half),
        uv: Vec2::ZERO,
        color: Vec4::new((x + 1.0) / 2.0, (z + 1.0) / 2.0, 0.25, 1.0),
        normal: Vec3::Y,
        tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
    };
    let corners = [
        corner(-1.0, 1.0),
        corner(1.0, 1.0),
        corner(1.0, -1.0),
        corner(-1.0, -1.0),
    ];
    add_model(meshes, "ramped floor", &corners, &[0, 1, 2, 2, 3, 0])
}

/// The raster's solid glass bends what's behind it as paths traced do.
///
/// A smooth sphere of IOR 1.5 stands over an unlit floor whose colors tell where it is
/// ([`ramped_floor`]), under a uniform sky of 0.5, seen from above at a slant. It's clear, then
/// absorbs toward cyan. Where the view meets the sphere at a cosine above 0.85, each pixel's light
/// is within 0.03 of 1,024 paths', six times their noise, and their mean within 0.002: within 0.03
/// of the floor's width, as the floor's colors place it. Out toward the sphere's edge, the paths
/// reflect the floor at a glance, where the raster reflects the sky (docs/DEFECTS.md), and the
/// floor's far edge shows through it, which the paths' pixels take a share of.
///
/// Then it's hollow, its wall a hundredth as thick as it's wide, of glass that passes as much
/// through that wall. Its far wall colors what shows as its near one does (`beyond_main` in
/// model.slang), without which red would be 3.3 times as bright. The far wall doesn't bend it, so
/// the mean may stray by 0.004.
///
/// From half way down inside the cyan ball, the floor straight below is darkened over that half once,
/// within 0.01.
///
/// On lavapipe it draws only the raster, under validation: the paths' 1,024 frames take minutes
/// there.
pub(crate) fn the_rasters_solid_glass_bends_light_as_paths_traced_do() {
    const SIZE: u32 = 96;
    const CENTER: Vec3 = Vec3::new(0.0, 1.3, 0.0);
    let eye = Vec3::new(0.0, 4.0, 4.0);
    let forward = (Vec3::new(0.0, 1.1, 0.0) - eye).normalize();
    let right = forward.cross(Vec3::Y).normalize();
    let up = right.cross(forward);
    let viewpoint = Viewpoint {
        position: eye.as_dvec3(),
        rotation: Quat::from_mat3(&math::Mat3::from_cols(right, up, -forward)),
        projection: Projection::Perspective {
            fov: math::to_radians(40.0),
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    // The pixels whose view meets the sphere at a cosine above 0.85.
    let world_from_clip = viewpoint.view_projection(1.0).inverse();
    let middle: Vec<usize> = (0..SIZE * SIZE)
        .filter(|&at| {
            let [x, y] = [at % SIZE, at / SIZE].map(|side| (side as f32 + 0.5) / SIZE as f32);
            let far = world_from_clip.project_point3(Vec3::new(2.0 * x - 1.0, 2.0 * y - 1.0, 0.5));
            let way = (far - eye).normalize();
            let along = (CENTER - eye).dot(way);
            let apart = (CENTER - eye - along * way).length_squared();
            apart < 1.0 && {
                let hit = eye + (along - (1.0 - apart).sqrt()) * way;
                (hit - CENTER).normalize().dot(-way) > 0.85
            }
        })
        .map(|at| at as usize)
        .collect();
    assert!(
        middle.len() > 500,
        "{} pixels meet the sphere",
        middle.len()
    );
    let cyan = Volume {
        attenuation_color: Vec3::new(0.3, 0.8, 0.9),
        attenuation_distance: 1.0,
    };
    let walled = Volume {
        attenuation_distance: 0.02,
        ..cyan
    };
    let cases = [
        ("clear", None, false, 0.03, 0.002),
        ("cyan", Some(cyan), false, 0.03, 0.002),
        ("hollow", Some(walled), true, 0.03, 0.004),
    ];
    for (name, absorbs, hollow, most_off, mean_off) in cases {
        let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
            return;
        };
        renderer.read_light(true);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [0.5; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let floor = ramped_floor(&mut stores.meshes, 8.0);
        let (mut vertices, mut indices) = sphere_of(1.0, 48, 96);
        if hollow {
            // The wall's inside, facing the hollow.
            let (inner, turned) = sphere_of(0.98, 48, 96);
            let first = vertices.len() as u32;
            vertices.extend(inner.into_iter().map(|vertex| ModelVertex {
                normal: -vertex.normal,
                ..vertex
            }));
            indices.extend(turned.iter().rev().map(|index| first + index));
        }
        let ball = add_model(&mut stores.meshes, "ball", &vertices, &indices);
        let unlit = stores.materials.add(&Material {
            unlit: true,
            double_sided: true,
            ..Material::default()
        });
        let glass = stores.materials.add(&Material {
            workflow: metallic(0.0, 0.0),
            transmission: 1.0,
            volume: Some(absorbs.unwrap_or(Volume {
                attenuation_color: Vec3::ONE,
                attenuation_distance: f32::INFINITY,
            })),
            ..Material::default()
        });
        let floor = MeshDraw::with_material(floor, unlit, &stores.materials, &mut stores.shaders);
        let ball = MeshDraw::with_material(ball, glass, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(Mat4::IDENTITY, &floor, 0);
        draws.push_draw(Mat4::from_translation(CENTER), &ball, 0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let raster = light_read(&renderer);
        if name == "cyan" {
            let within = Viewpoint {
                position: (CENTER - 0.5 * Vec3::Y).as_dvec3(),
                rotation: Quat::from_rotation_x(-FRAC_PI_2),
                ..viewpoint
            };
            render_without_ui(&mut renderer, stores.data(viewport, within, &draws));
            let light = light_read(&renderer);
            let first = (SIZE / 2 - 1) * (SIZE + 1);
            let below = [0, 1, SIZE, SIZE + 1].map(|beside| light[(first + beside) as usize]);
            let below = below.iter().sum::<Vec3>() / 4.0;
            // What the face passes head-on of the floor's middle, and reflects of the sky.
            let passed = cyan.attenuation_color.map(math::libm::sqrtf) * 0.96;
            let expected = Vec3::new(0.5, 0.5, 0.25) * passed + 0.04 * 0.5;
            let off = (below - expected).abs().max_element();
            println!("cyan, from inside: {below} for {expected}");
            assert!(
                off < 0.01,
                "from inside: {below} for {expected}, {off:.4} off"
            );
        }
        if renderer.gpu_name().contains("llvmpipe") {
            harness::skip("traced comparison takes too many frames on lavapipe");
            continue;
        }
        let view = (viewport, viewpoint, &draws);
        let traced = traced_light(&mut renderer, &mut stores, view, 1024, TRACED_BOUNCES);
        let (mut most, mut most_at, mut signed) = (0.0f32, 0, Vec3::ZERO);
        for &at in &middle {
            let off = raster[at] - traced[at];
            signed += off;
            if off.abs().max_element() > most {
                (most, most_at) = (off.abs().max_element(), at);
            }
        }
        let signed = signed / middle.len() as f32;
        let [x, y] = [most_at as u32 % SIZE, most_at as u32 / SIZE];
        let summary = format!(
            "{name}: {} pixels, their mean off by {signed}, the farthest {most:.4} at [{x}, {y}]: \
             raster {}, traced {}",
            middle.len(),
            raster[most_at],
            traced[most_at]
        );
        println!("{summary}");
        assert!(most < most_off, "a pixel strays too far: {summary}");
        assert!(
            signed.abs().max_element() < mean_off,
            "the mean strays: {summary}"
        );
    }
}

/// The raster's frosted glass blurs what's behind it as paths traced do.
///
/// Rough glass stands over an unlit floor black to the left of X = 0 and white to the right, seen
/// straight down under a uniform sky of 0.1: a pane, a thin wall of clear glass, 3 over the floor
/// at roughness 0.3 and 1 over it at roughness 0.6; then a slab of clear glass 1.5 thick, 0.5 over
/// the floor, at roughness 0.6. Across the view's middle rows, each column's light, as the floor's
/// edge rises through the glass from black to white, is within 0.035 of 1,024 paths': each of a
/// pane's, and each of the slab's 12 pixels or more inside its sides. The blur keeps GGX's long
/// tails: a Gaussian as wide at half its height as GGX's lobe would leave the rise half as wide as
/// the paths'.
///
/// On lavapipe it draws only the raster, under validation: the paths' 1,024 frames take minutes
/// there.
pub(crate) fn the_rasters_frosted_glass_blurs_as_paths_traced_do() {
    const SIZE: u32 = 128;
    // The slab's faces: a unit cube's, from `rough_glass_vanishes_in_a_uniform_sky`, 2.5 across,
    // 1.5 tall and 0.5 over the floor.
    let slab: Vec<[Vec3; 4]> = [Vec3::Z, Vec3::X, Vec3::Y]
        .into_iter()
        .flat_map(|axis| {
            let (u, v) = (
                Vec3::new(axis.z, axis.x, axis.y),
                Vec3::new(axis.y, axis.z, axis.x),
            );
            [(axis, u, v), (-axis, v, u)].map(|(out, u, v)| {
                [-u - v, u - v, u + v, v - u].map(|at| {
                    (out + at) * 0.5 * Vec3::new(2.5, 1.5, 2.5) + Vec3::new(0.0, 1.25, 0.0)
                })
            })
        })
        .collect();
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    let cases = [
        ("a pane at roughness 0.3", 0.3, Some(3.0)),
        ("a pane at roughness 0.6", 0.6, Some(1.0)),
        ("a slab at roughness 0.6", 0.6, None),
    ];
    for (name, roughness, pane_height) in cases {
        let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
            return;
        };
        renderer.read_light(true);
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let unlit = |gray: f32| Material {
            base_color: Vec4::new(gray, gray, gray, 1.0),
            unlit: true,
            double_sided: true,
            ..Material::default()
        };
        let [black, white] = [unlit(0.0), unlit(1.0)].map(|material| {
            let material = stores.materials.add(&material);
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
        });
        let mut draws = Draws::default();
        draws.push_draw(facing_up(20.0, Vec3::new(-10.0, 0.0, 0.0)), &black, 0);
        draws.push_draw(facing_up(20.0, Vec3::new(10.0, 0.0, 0.0)), &white, 0);
        match pane_height {
            Some(height) => {
                let pane = stores.materials.add(&Material {
                    workflow: metallic(0.0, roughness),
                    transmission: 1.0,
                    double_sided: true,
                    ..Material::default()
                });
                let pane =
                    MeshDraw::with_material(square, pane, &stores.materials, &mut stores.shaders);
                draws.push_draw(facing_up(4.0, Vec3::new(0.0, height, 0.0)), &pane, 0);
            }
            None => {
                let glass = Finish::Glass {
                    color: Vec3::ONE,
                    roughness,
                    ior: 1.5,
                    absorbs: None,
                };
                let vertices = flat(slab.iter().map(|corners| (corners, &uvs)));
                draw_triangles(&mut stores, &mut draws, name, &vertices, &glass.material());
            }
        }
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [0.1; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let viewpoint = looking_down(Vec3::new(0.0, 6.0, 0.0), 4.0, 10.0);
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let raster = light_read(&renderer);
        if renderer.gpu_name().contains("llvmpipe") {
            harness::skip("traced comparison takes too many frames on lavapipe");
            continue;
        }
        let view = (viewport, viewpoint, &draws);
        let traced = traced_light(&mut renderer, &mut stores, view, 1024, TRACED_BOUNCES);
        // Each column's mean light over the middle rows.
        let profile = |light: &[Vec3]| -> Vec<f32> {
            (0..SIZE)
                .map(|x| {
                    let rows = 48..80;
                    let sum: f32 = rows.clone().map(|y| light[(y * SIZE + x) as usize].y).sum();
                    sum / rows.len() as f32
                })
                .collect()
        };
        let [shown, paths] = [&raster, &traced].map(|light| profile(light));
        // The slab's columns 12 or more inside its sides, which its rough ways leave through as
        // paths traced find them, where the raster finds only its far face. A pane spans the view.
        let columns = if pane_height.is_some() {
            0..SIZE
        } else {
            36..92
        };
        let (most, at) =
            (columns.map(|x| (x as usize, (shown[x as usize] - paths[x as usize]).abs()))).fold(
                (0.0f32, 0),
                |most, (x, off)| {
                    if off > most.0 { (off, x) } else { most }
                },
            );
        let summary = format!(
            "{name}: the farthest column {at} off by {most:.4}, the raster's {} against the \
             paths' {}; the ends {} and {} against {} and {}",
            shown[at],
            paths[at],
            shown[0],
            shown[SIZE as usize - 1],
            paths[0],
            paths[SIZE as usize - 1]
        );
        println!("{summary}");
        assert!(most < 0.035, "{summary}");
    }
}

/// A gray diffuse floor, 40 across at y = 0, as paths traced and the raster light it alike.
fn gray_floor(stores: &mut Stores, square: Mesh<PackedVertex>) -> MeshDraw {
    let material = stores.materials.add(&Material {
        base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        // Diffuse alone: a specular color of 0 reflects nothing.
        workflow: Workflow::SpecularGlossiness {
            specular: Vec3::ZERO,
            glossiness: 0.0,
        },
        ..Material::default()
    });
    MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
}

/// The raster's glass passes the sun's light as paths traced pass it: what its slab lets through
/// along the light, colored.
///
/// A gray diffuse floor lies under the sun, 40 degrees from straight down, with no sky, and a
/// smooth thin pane 2.4 across, 2 above it, seen straight down. Beside the pane, where the sun comes
/// through it, the floor's light is within 2% of 128 paths' each channel, as is the open floor's.
/// The panes are clear, tinted (0.9, 0.5, 0.3), and tinted so blending at alpha 0.5. Paths pass a
/// smooth thin wall's light to their shadow rays by its slab (trace.slang's `passed`), and the
/// raster casts it by the shadows' maps of what glass lets through (`passing_main` in model.slang).
/// A pane of transmission below 1 is part diffuse, and the light it scatters back onto the floor
/// isn't the raster's to show.
///
/// On lavapipe it draws only the raster, under validation: the paths' frames take minutes there.
pub(crate) fn the_rasters_glass_passes_sunlight_as_paths_traced_do() {
    const SIZE: u32 = 64;
    let tint = Vec3::new(0.9, 0.5, 0.3);
    let cases = [
        ("clear", Vec3::ONE, 1.0),
        ("tinted", tint, 1.0),
        ("tinted, blending at alpha 0.5", tint, 0.5),
    ];
    let (sine, cosine) = math::libm::sincosf(math::to_radians(40.0));
    for (name, color, alpha) in cases {
        let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
            return;
        };
        renderer.read_light(true);
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let floor = gray_floor(&mut stores, square);
        let pane = stores.materials.add(&Material {
            base_color: color.extend(alpha),
            workflow: metallic(0.0, 0.0),
            alpha: if alpha < 1.0 {
                AlphaMode::Blend
            } else {
                AlphaMode::Opaque
            },
            double_sided: true,
            transmission: 1.0,
            ..Material::default()
        });
        let pane = MeshDraw::with_material(square, pane, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        // From x -2.4 to 0; the sun's light through it falls 1.68 further along +X.
        draws.push_draw(facing_up(2.4, Vec3::new(-1.2, 2.0, 0.0)), &pane, 0);
        stores.lights = vec![RenderLight {
            color: Vec3::splat(4.0),
            ..sun(Vec3::new(sine, -cosine, 0.0), Some(20.0))
        }];
        // 6 units across, about 10.7 pixels a unit.
        let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 6.0, 10.0);
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let raster = light_read(&renderer);
        if renderer.gpu_name().contains("llvmpipe") {
            harness::skip("traced comparison takes too many frames on lavapipe");
            continue;
        }
        let view = (viewport, viewpoint, &draws);
        let traced = traced_light(&mut renderer, &mut stores, view, 128, TRACED_BOUNCES);
        // Beside the pane, x 0.4 to 1.3, where the sun comes through it and the view doesn't; and
        // the open floor, x 2.1 to 2.8.
        for (center, half, place) in [([41, 32], 5, "beside the pane"), ([58, 32], 4, "open")] {
            let [raster, traced] =
                [&raster, &traced].map(|light| light_mean(light, SIZE, center, half));
            let off = (raster / traced - 1.0).abs().max_element();
            println!("{name}, {place}: raster {raster}, traced {traced}: {off:.4} off");
            assert!(
                off < 0.02,
                "{name}, {place}: raster {raster}, traced {traced}: {off:.4} off"
            );
        }
    }
}

/// The raster's solid glass passes the sun's light that its faces and its absorption leave, and
/// glass passes nothing to what's nearer the light than it.
///
/// A gray diffuse floor lies under the sun, 30 degrees from straight down, with no sky, seen
/// straight down. A slab of smooth glass 2 across and 0.5 thick stands 2 over it, absorbing toward
/// cyan: (0.5, 0.8, 0.9) left at a distance of 1. Beside the slab, where the sun comes through its
/// top and bottom, the floor's light is the open floor's times what each face's Fresnel leaves at
/// the sun's cosine and Beer and Lambert's law along the sun's straight way through it, within 1%
/// each channel. It's seen from 5, 35, 60 and 90 over the floor, through a view 100 deep, whose
/// even split puts the floor in each cascade in turn. Then an opaque plate stands 1.5 over the
/// floor, under a clear pane 3 over it and over such a slab: beside the pane, the plate's light is
/// its own open light times what the pane lets through, within 1%, as if no slab were under it.
pub(crate) fn the_rasters_solid_glass_absorbs_the_sunlight_it_passes() {
    const SIZE: u32 = 64;
    let absorbs = (Vec3::new(0.5, 0.8, 0.9), 1.0);
    let slab = Finish::Glass {
        color: Vec3::ONE,
        roughness: 0.0,
        ior: 1.5,
        absorbs: Some(absorbs),
    };
    // A box's faces, from `low` to `high`, each facing out.
    let cube = |low: Vec3, high: Vec3| -> Vec<[Vec3; 4]> {
        [Vec3::Z, Vec3::X, Vec3::Y]
            .into_iter()
            .flat_map(|axis| {
                let (u, v) = (
                    Vec3::new(axis.z, axis.x, axis.y),
                    Vec3::new(axis.y, axis.z, axis.x),
                );
                [(axis, u, v), (-axis, v, u)].map(|(out, u, v)| {
                    [-u - v, u - v, u + v, v - u]
                        .map(|at| low + (out + at + Vec3::ONE) * 0.5 * (high - low))
                })
            })
            .collect()
    };
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    let (sine, cosine) = math::libm::sincosf(math::to_radians(30.0));
    let light = RenderLight {
        color: Vec3::splat(4.0),
        ..sun(Vec3::new(sine, -cosine, 0.0), Some(100.0))
    };
    let viewport = filling([SIZE, SIZE]);
    // Seen from `height` over the floor.
    let lit = |boxes: &[(Vec3, Vec3)], plate: bool, height: f32| {
        let viewpoint = looking_down(Vec3::new(0.0, height, 0.0), 6.0, 100.0);
        let mut renderer = renderer(SIZE, SIZE);
        renderer.read_light(true);
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let floor = gray_floor(&mut stores, square);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        if plate {
            // The plate from x -1 to 2.8, and the clear pane over it from x -2.4 to 0.
            draws.push_draw(facing_up(3.8, Vec3::new(0.9, 1.5, 0.0)), &floor, 0);
            let pane = Finish::Pane {
                color: Vec3::ONE,
                roughness: 0.0,
                ior: 1.5,
            };
            let pane = stores.materials.add(&pane.material());
            let pane =
                MeshDraw::with_material(square, pane, &stores.materials, &mut stores.shaders);
            draws.push_draw(facing_up(2.4, Vec3::new(-1.2, 3.0, 0.0)), &pane, 0);
        }
        for (i, &(low, high)) in boxes.iter().enumerate() {
            let vertices = flat(cube(low, high).iter().map(|corners| (corners, &uvs)));
            let name = ["slab", "slab under the plate"][i];
            draw_triangles(&mut stores, &mut draws, name, &vertices, &slab.material());
        }
        stores.lights = vec![light];
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        light_read(&renderer)
    };
    // The slab from x -2.2 to -0.2, 2 to 2.5 over the floor; the sun through its top and bottom
    // falls from x -0.76 to 0.96. The floor beside it, x 0.08 to 0.83, against the open floor, x
    // 2.1 to 2.8.
    let (color, distance) = absorbs;
    let face = 1.0 - fresnel_dielectric(f64::from(cosine), 1.5);
    let way = 0.5 / f64::from(cosine);
    let absorbed = (color.as_dvec3().ln() / f64::from(distance) * way).exp();
    let passed = face * face * absorbed;
    for height in [5.0, 35.0, 60.0, 90.0] {
        let slab = (Vec3::new(-2.2, 2.0, -1.0), Vec3::new(-0.2, 2.5, 1.0));
        let floor = lit(&[slab], false, height);
        let [beside, open] = [([37, 32], 4), ([58, 32], 4)]
            .map(|(center, half)| light_mean(&floor, SIZE, center, half).as_dvec3());
        let off = (beside / open / passed - DVec3::ONE).abs().max_element();
        println!(
            "from {height}: beside the slab {:.4} passed, {off:.4} off",
            beside / open
        );
        assert!(
            off < 0.01,
            "from {height}, beside the slab, {beside} against {open} open: {:.4} passed, not \
             {passed}, {off:.4} off",
            beside / open
        );
    }
    // The slab under the plate's lit part, x 0 to 1, 0.5 to 1 over the floor. The pane's light
    // falls on the plate from x -1.53 to 0.87: the plate beside the pane, x 0.17 to 0.73, against
    // its open part, x 1.6 to 2.4.
    let plate = lit(
        &[(Vec3::new(0.0, 0.5, -1.0), Vec3::new(1.0, 1.0, 1.0))],
        true,
        5.0,
    );
    let [beside, open] = [([36, 32], 3), ([53, 32], 4)]
        .map(|(center, half)| light_mean(&plate, SIZE, center, half).as_dvec3());
    let passed = slab_passes(f64::from(cosine), 1.5, DVec3::ONE);
    let off = (beside / open / passed - DVec3::ONE).abs().max_element();
    assert!(
        off < 0.01,
        "on the plate, {beside} against {open} open: {:.4} passed, not {passed}, {off:.4} off",
        beside / open
    );
}

/// The raster's glass reflects what the view shows, as paths traced reflect it.
///
/// A smooth thin pane of clear glass lies 0.5 over a black unlit floor, under a uniform sky of 0.1,
/// seen from above at a slant, and a wall stands beyond it, unlit, its colors telling where it is
/// ([`ramped_floor`]). Each pixel of the pane whose mirror way meets the wall where the view shows
/// it is within 2% of what the pane's slab reflects there of the wall's light, and their mean within
/// 0.5%: what paths traced find by the pane's reflection, which is a delta. The view's copy before
/// glass gives the reflection (`found_shown` in refraction.slang). The view shows the wall's top,
/// which steps too far apart pass over, and no ray finds what they miss.
pub(crate) fn the_rasters_glass_reflects_what_the_view_shows() {
    const SIZE: u32 = 96;
    let eye = Vec3::new(0.0, 2.5, 3.0);
    let forward = (Vec3::new(0.0, 0.5, -1.5) - eye).normalize();
    let right = forward.cross(Vec3::Y).normalize();
    let up = right.cross(forward);
    let viewpoint = Viewpoint {
        position: eye.as_dvec3(),
        rotation: Quat::from_mat3(&math::Mat3::from_cols(right, up, -forward)),
        projection: Projection::Perspective {
            fov: math::to_radians(50.0),
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    let mut renderer = renderer(SIZE, SIZE);
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [0.1; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let ramp = ramped_floor(&mut stores.meshes, 8.0);
    let unlit = |gray: f32| Material {
        base_color: Vec4::new(gray, gray, gray, 1.0),
        unlit: true,
        double_sided: true,
        ..Material::default()
    };
    let [black, white] = [unlit(0.0), unlit(1.0)].map(|material| stores.materials.add(&material));
    let pane = stores.materials.add(
        &Finish::Pane {
            color: Vec3::ONE,
            roughness: 0.0,
            ior: 1.5,
        }
        .material(),
    );
    let floor = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
    let wall = MeshDraw::with_material(ramp, white, &stores.materials, &mut stores.shaders);
    let pane = MeshDraw::with_material(square, pane, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    // The ramp stood up at z = -3.5, its top 2.2 over the floor: its point x, z at x, z - 1.8.
    let standing = Mat4::from_rotation_translation(
        Quat::from_rotation_x(-FRAC_PI_2),
        Vec3::new(0.0, -1.8, -3.5),
    );
    draws.push_draw(standing, &wall, 0);
    // From x -2 to 2 and z -3 to 1.
    draws.push_draw(facing_up(4.0, Vec3::new(0.0, 0.5, -1.0)), &pane, 0);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let light = light_read(&renderer);
    let clip_from_world = viewpoint.view_projection(1.0);
    let world_from_clip = clip_from_world.inverse();
    let (mut most, mut most_at, mut sum, mut count) = (0.0f64, 0, DVec3::ZERO, 0);
    for at in 0..SIZE * SIZE {
        let [x, y] = [at % SIZE, at / SIZE].map(|side| (side as f32 + 0.5) / SIZE as f32);
        let far = world_from_clip.project_point3(Vec3::new(2.0 * x - 1.0, 2.0 * y - 1.0, 0.5));
        let way = (far - eye).normalize();
        // Where it meets the pane, well inside its sides, and lets through only the floor.
        let t = (0.5 - eye.y) / way.y;
        let on = eye + t * way;
        if !(t > 0.0 && on.x.abs() < 1.6 && on.z > -2.1 && on.z < 0.6) {
            continue;
        }
        // Where its mirror way meets the wall, which the view must show away from its edges.
        let mirrored = Vec3::new(way.x, -way.y, way.z);
        let met = on + (-3.5 - on.z) / mirrored.z * mirrored;
        let shown = clip_from_world.project_point3(met);
        let inside = shown.truncate().abs().max_element() < 0.8;
        if !(mirrored.z < 0.0 && met.x.abs() < 3.5 && met.y > 0.8 && met.y < 2.2 && inside) {
            continue;
        }
        let color = DVec3::new(
            f64::from((met.x / 4.0 + 1.0) / 2.0),
            f64::from(((met.y + 1.8) / 4.0 + 1.0) / 2.0),
            0.25,
        );
        let expected = slab_reflects(f64::from(-way.y), 1.5, DVec3::ONE) * color;
        let off = (light[at as usize].as_dvec3() / expected - DVec3::ONE)
            .abs()
            .max_element();
        if off > most {
            (most, most_at) = (off, at);
        }
        sum += light[at as usize].as_dvec3() / expected;
        count += 1;
    }
    assert!(count > 300, "{count} pixels reflect the wall");
    let mean = (sum / f64::from(count) - DVec3::ONE).abs().max_element();
    let [x, y] = [most_at % SIZE, most_at / SIZE];
    let summary = format!(
        "{count} pixels, their mean {mean:.4} off, the farthest {most:.4} off at [{x}, {y}]: {}",
        light[most_at as usize]
    );
    println!("{summary}");
    assert!(most < 0.02 && mean < 0.005, "{summary}");
}

/// The raster's glass reflects what's behind the camera where the frame traces its reflections.
///
/// A smooth thin pane of clear glass lies 0.5 over a black unlit floor, seen straight down under a
/// uniform sky, and a red unlit wall hangs over the camera's left. With `ray_traced`, the pane's
/// left reflects the wall as its slab reflects it, and its right the sky, within 2% of the strongest
/// channel, under TAA too, where half its pixels trace each frame. Without, both reflect the sky.
pub(crate) fn the_rasters_glass_reflects_whats_behind_the_camera() {
    const SIZE: u32 = 64;
    const SKY: f32 = 0.1;
    const RED: Vec3 = Vec3::new(1.2, 0.04, 0.04);
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let unlit = |color: Vec3| Material {
        base_color: color.extend(1.0),
        unlit: true,
        ..Material::default()
    };
    let pane = Finish::Pane {
        color: Vec3::ONE,
        roughness: 0.0,
        ior: 1.5,
    };
    let [floor, wall, pane] = [unlit(Vec3::ZERO), unlit(RED), pane.material()].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let mut draws = Draws::default();
    draws.push_draw(facing_up(12.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(facing_up(12.0, Vec3::new(0.0, 0.5, 0.0)), &pane, 0);
    // Facing down over the camera, x from -6 to -0.5.
    let over = Mat4::from_scale_rotation_translation(
        Vec3::new(5.5, 10.0, 1.0),
        Quat::from_rotation_x(FRAC_PI_2),
        Vec3::new(-3.25, 4.0, 0.0),
    );
    draws.push_draw(over, &wall, 0);
    let eye = Vec3::new(0.0, 2.0, 0.0);
    let viewpoint = Viewpoint {
        position: eye.as_dvec3(),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let (none, taa) = (Antialiasing::None, Antialiasing::Taa);
    for (ray_traced, antialiasing) in [(false, none), (true, none), (true, taa)] {
        // The first frames build what rays walk.
        for _ in 0..8 {
            let data = RenderData {
                antialiasing,
                reflections: Some(Reflections {
                    ray_traced,
                    ..Reflections::default()
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let light = light_read(&renderer);
        for (side, x) in [("left", 16), ("right", 48)] {
            let way = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let slope = way * math::libm::tanf(PI / 6.0);
            let cosine = 1.0 / (1.0 + slope * slope).sqrt();
            let mirrored = if ray_traced && side == "left" {
                RED
            } else {
                Vec3::splat(SKY)
            };
            let expected = slab_reflects(f64::from(cosine), 1.5, DVec3::ONE) * mirrored.as_dvec3();
            let shown = light[(SIZE / 2 * SIZE + x) as usize].as_dvec3();
            let off = (shown - expected).abs().max_element() / expected.max_element();
            assert!(
                off < 0.02,
                "{side}, traced: {ray_traced}, {antialiasing:?}: {shown} for {expected}, {off:.4} off"
            );
        }
    }
    shut_down(renderer);
}

/// What blends splits at the raster's nearest glass, a fragment at a time: glass covers what's
/// behind it as it covers what's opaque, and what's in front covers the glass.
///
/// A smooth pane, which multiplies what's behind it, and a rough one, which lets through the view
/// as drawn before glass, lie side by side over an unlit floor, seen straight down. Glass seen so
/// shows what's behind it times what it lets through, plus its own light: floors of two grays give
/// both at each pixel. A blended sheet crosses the panes along the view's middle row. Where it's
/// behind the glass, it shows through as the floor does; where it's in front, it covers the glass
/// by its alpha. Particles of the sheet's color, square, behind and in front of each pane, show
/// alike.
pub(crate) fn what_blends_splits_at_the_rasters_nearest_glass() {
    const SIZE: u32 = 64;
    #[derive(Clone, Copy, PartialEq)]
    enum Over {
        Nothing,
        Sheet,
        Particles,
    }
    let viewpoint = looking_down(Vec3::new(0.0, 10.0, 0.0), 6.0, 100.0);
    let viewport = filling([SIZE, SIZE]);
    let (alpha, color) = (0.6, Vec3::new(1.0, 0.7, 0.4));
    let [dark, light] = [0.2, 0.8];
    // The sheet rises toward the eye as z falls, through the glass's height, 3, where z is 0.
    let tilt = math::libm::atanf(0.5);
    let sheet_height = |z: f32| 3.0 - 0.5 * z;
    // Over each pane, behind it and in front.
    let particles_at =
        [-2.0, 2.0].map(|x| [(1.5, 1.5), (5.0, -1.5)].map(|(y, z)| Vec3::new(x, y, z)));
    // Squares 2.8 wide, born at tick 0 if `born` and drawn at tick 64, each where it's born.
    let particle = |id: u64, at: Vec3, born: bool| {
        let at = Mat4::from_translation(at);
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
        let emission = Emission {
            shape: EmitterShape::Point,
            speed: [0.0; 2],
            lifetime: [10.0; 2],
            spin: [0.0; 2],
            acceleration: Vec3::ZERO,
            drag: 0.0,
            size: [2.8; 2],
            color: [color.extend(alpha); 2],
            texture: Some(Texture::WHITE),
            cells: [1, 1],
            additive: false,
            lit: false,
            stretch: 0.0,
            softness: 0.0,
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
    let lit = |floor: f32, over: Over| {
        let mut renderer = renderer(SIZE, SIZE);
        renderer.read_light(true);
        let mut stores = Stores::default();
        // Glass takes the sky's light: without light to see by, it covers as other materials do.
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [0.1; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let unlit = |color: Vec4, alpha| Material {
            base_color: color,
            unlit: true,
            alpha,
            double_sided: true,
            ..Material::default()
        };
        let mut drawn = |material: &Material| {
            let material = stores.materials.add(material);
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
        };
        let ground = drawn(&unlit(Vec3::splat(floor).extend(1.0), AlphaMode::Opaque));
        let [smooth, rough] = [0.0, 0.2].map(|roughness| {
            let pane = Finish::Pane {
                color: Vec3::new(0.9, 0.5, 0.3),
                roughness,
                ior: 1.5,
            };
            drawn(&pane.material())
        });
        let sheet = drawn(&unlit(color.extend(alpha), AlphaMode::Blend));
        let scene = |born: bool| {
            let mut draws = Draws::default();
            draws.push_draw(facing_up(40.0, Vec3::ZERO), &ground, 0);
            // The smooth pane from x -4 to 0 and the rough one from 0 to 4, each 8 deep.
            let lying = Quat::from_rotation_x(-FRAC_PI_2);
            for (glass, x) in [(&smooth, -2.0), (&rough, 2.0)] {
                let size = Vec3::new(4.0, 8.0, 1.0);
                let placed =
                    Mat4::from_scale_rotation_translation(size, lying, Vec3::new(x, 3.0, 0.0));
                draws.push_draw(placed, glass, 0);
            }
            if over == Over::Sheet {
                let scale = Vec3::new(8.0, 8.0 / math::libm::cosf(tilt), 1.0);
                let tilted = Quat::from_rotation_x(-FRAC_PI_2 + tilt);
                let placed = Mat4::from_scale_rotation_translation(scale, tilted, Vec3::Y * 3.0);
                draws.push_draw(placed, &sheet, 0);
            }
            if over == Over::Particles {
                for (id, &at) in (1..).zip(particles_at.as_flattened()) {
                    draws.push_particles(particle(id, at, born));
                }
            }
            draws
        };
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            &scene(false),
        );
        render_without_ui(
            &mut renderer,
            stores.data(viewport, viewpoint, &scene(true)),
        );
        light_read(&renderer)
    };
    let dark_floor = lit(dark, Over::Nothing);
    let light_floor = lit(light, Over::Nothing);
    let world_from_clip = viewpoint.view_projection(1.0).inverse();
    for over in [Over::Sheet, Over::Particles] {
        let shown = lit(light, over);
        // Of each pane, in front and behind: pixels, the farthest off, and how far what blends
        // over the glass would be from what shows behind it.
        let mut seen = [[(0, 0.0f32, 0.0f32); 2]; 2];
        for at in 0..SIZE * SIZE {
            let [x, y] = [at % SIZE, at / SIZE].map(|side| (side as f32 + 0.5) / SIZE as f32);
            let point =
                world_from_clip.project_point3(Vec3::new(2.0 * x - 1.0, 2.0 * y - 1.0, 0.5));
            // Away from the panes' seam, from where the sheet crosses them, and from the
            // particles' edges, which rough glass blurs.
            let height = if over == Over::Sheet {
                let height = sheet_height(point.z);
                ((height - 3.0).abs() >= 0.4).then_some(height)
            } else {
                let inside = |at: &Vec3| (point.x - at.x).abs().max((point.z - at.z).abs()) < 0.6;
                (particles_at.as_flattened().iter())
                    .find(|at| inside(at))
                    .map(|at| at.y)
            };
            let Some(height) = height.filter(|_| point.x.abs() >= 0.75) else {
                continue;
            };
            let at = at as usize;
            let passes = (light_floor[at] - dark_floor[at]) / (light - dark);
            let own = light_floor[at] - passes * light;
            let covering = alpha * color + (1.0 - alpha) * light_floor[at];
            let behind = height < 3.0;
            let expected = if behind {
                passes * (alpha * color + (1.0 - alpha) * light) + own
            } else {
                covering
            };
            let off = (shown[at] / expected - Vec3::ONE).abs().max_element();
            let unsplit = (covering / expected - Vec3::ONE).abs().max_element();
            let entry = &mut seen[usize::from(point.x > 0.0)][usize::from(behind)];
            *entry = (entry.0 + 1, entry.1.max(off), entry.2.max(unsplit));
        }
        let summary = format!("{seen:?}");
        let name = ["the sheet", "the particles"][usize::from(over == Over::Particles)];
        println!("{name}, of the smooth and the rough pane, in front and behind: {summary}");
        let least = if over == Over::Sheet { 300 } else { 100 };
        for (pane, sides) in seen.iter().enumerate() {
            for (behind, &(count, most, unsplit)) in sides.iter().enumerate() {
                let case = format!("{name}, pane {pane}, behind {behind}: {summary}");
                assert!(count > least && most < 0.01, "{case}");
                // What blends behind the glass shows otherwise than over it.
                assert!(behind == 0 || unsplit > 0.1, "{case}");
            }
        }
    }
}

/// A pane of glass, smooth and thin, of color C and transmission 0.8, seen straight down over an
/// unlit floor, under no sky or lights. Through it, the floor shows times its glass's share, 0.8,
/// of what its slab lets through head-on, C (1 - F)² / (1 - (C F)²), F 0.04, as Cycles' thin glass
/// passes light. Within 2% each channel. Opaque, the pane shows black; a path through it that
/// stopped showing unlit colors would too.
pub(crate) fn path_traced_glass_passes_its_share_of_whats_behind() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    const FLOOR: f32 = 0.8;
    let tint = Vec3::new(0.9, 0.8, 0.7);
    let floor = Material {
        base_color: Vec4::new(FLOOR, FLOOR, FLOOR, 1.0),
        unlit: true,
        ..Material::default()
    };
    let pane = Material {
        base_color: tint.extend(1.0),
        workflow: metallic(0.0, 0.0),
        transmission: 0.8,
        ..Material::default()
    };
    let draws = square_over_a_floor(&mut stores, &floor, &pane);
    let viewpoint = looking_down(Vec3::new(0.0, 3.0, 0.0), 4.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    let [through, beside] = over_and_beside(&frame);
    let expected = 0.8 * slab_passes(1.0, 1.5, tint.as_dvec3()).as_vec3() * FLOOR;
    let off = (through / expected - 1.0).abs().max_element();
    assert!(
        off < 0.02,
        "through the pane, {through} against {expected}: {off:.3} off"
    );
    assert!(
        (beside - FLOOR).abs().max_element() < 0.01,
        "beside it, {beside}"
    );
}

/// A white diffuse floor under the sun, 10 degrees from straight down, with no sky, and a smooth
/// thin pane of glass of color C and transmission 1, double-sided, 2 above it, seen straight down.
/// Under the pane, where the sun comes through it, the floor shows the open floor's light times
/// what the pane's slab lets through on each crossing (dielectric.slang's `slab`), at the sun's
/// cosine and then the view's. Within 3% each channel: what the pane reflects between them adds
/// about 1%. Paths of no bounces find it too, as the pane isn't one. Shadow rays that the pane stops
/// leave the floor under it black, and an opaque pane shows its own color. The pane is drawn twice in
/// one place, and passes light once: an exact copy is traced once.
pub(crate) fn path_traced_sunlight_passes_through_glass() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let tint = Vec3::new(0.9, 0.8, 0.7);
    let materials = [
        // Diffuse alone: a specular color of 0 reflects nothing.
        Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::ZERO,
                glossiness: 0.0,
            },
            ..Material::default()
        },
        Material {
            base_color: tint.extend(1.0),
            workflow: metallic(0.0, 0.0),
            double_sided: true,
            transmission: 1.0,
            ..Material::default()
        },
    ];
    let [floor, pane] = materials.map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    // From x -1.8 to 0.6; the sun's light through it falls 0.35 further along +X.
    for _ in 0..2 {
        draws.push_draw(facing_up(2.4, Vec3::new(-0.6, 2.0, 0.0)), &pane, 0);
    }
    let cosine = math::libm::cosf(math::to_radians(10.0));
    let sine = math::libm::sinf(math::to_radians(10.0));
    stores.lights = vec![RenderLight {
        color: Vec3::splat(4.0),
        ..sun(Vec3::new(sine, -cosine, 0.0), None)
    }];
    // 6 units across, about 10.7 pixels a unit.
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 6.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    renderer.read_light(true);
    let color = tint.as_dvec3();
    let passed =
        (slab_passes(f64::from(cosine), 1.5, color) * slab_passes(1.0, 1.5, color)).as_vec3();
    for bounces in [TRACED_BOUNCES, 0] {
        let view = (viewport, viewpoint, &draws);
        let light = traced_light(&mut renderer, &mut stores, view, 64, bounces);
        // Under the pane, x -0.9 to 0, where both the sun and the view come through it; and the open
        // floor, x 1.7 to 2.6.
        let [under, open] = [[27, 32], [55, 32]].map(|center| light_mean(&light, SIZE, center, 5));
        let off = (under / open / passed - 1.0).abs().max_element();
        assert!(
            off < 0.03,
            "in {bounces} bounces, {under} under the pane against {open} open: {:.3} passed, not \
             {passed}, {off:.3} off",
            under / open
        );
    }
}

/// A cube of white rough glass vanishes in a uniform sky, and so does a rough pane of it: paths
/// traced through each show the sky's light.
///
/// - Neither absorbs light, and each scattering keeps it whole. The solid's GGX gets back what it
///   scatters more than once by Cycles' multiscatter scale (trace.slang's `glass_again`), and the
///   pane's slab reflects what it doesn't pass (dielectric.slang's `slab`).
/// - The solid's BTDF rejects the microsurface's normals that face away from either way. Cycles'
///   evaluation takes light through them ([`Renderer::trace_glass_as_cycles`]), and shows the cube
///   5.2% too bright: 100 of its standard errors.
/// - Paths bounce up to 32 times. At 8 the cube loses 1.2% of the light, and at 16 too little to
///   show.
///
/// [`vanish_in_a_uniform_sky`] says how closely, 0.1% allowed for the tables' interpolation.
pub(crate) fn rough_glass_vanishes_in_a_uniform_sky() {
    const ROUGHNESS: f32 = 0.5;
    let solid = Finish::Glass {
        color: Vec3::ONE,
        roughness: ROUGHNESS,
        ior: 1.5,
        absorbs: None,
    };
    let pane = Finish::Pane {
        color: Vec3::ONE,
        roughness: ROUGHNESS,
        ior: 1.5,
    };
    vanish_in_a_uniform_sky(&[
        ("a cube", solid.material(), 6, 0.001),
        ("a pane", pane.material(), 1, 0.001),
    ]);
}

/// White under clearcoats vanishes in a uniform sky: paths traced off it show the sky's light, as
/// clearcoat.slang layers it.
///
/// - A cube of white metal of roughness 0.4 under a glossy clearcoat, car paint's layers, keeps all
///   of it: 0.2% is allowed for the tables' interpolation (src/ggx_layers/tests.rs).
/// - A cube of a white dielectric of IOR 1.8 under a rough clearcoat over 0.6 of it keeps all but 0.6
///   of the 1% or so its Fresnel's lean toward grazing costs.
/// - A cube of white rough glass and a pane of it keep all of it too, less what a glass's tables do
///   (`rough_glass_vanishes_in_a_uniform_sky`): what the clearcoat reflects, the glass doesn't get.
///   Given all of it, they'd show 4% too much and up.
pub(crate) fn clearcoats_vanish_in_a_uniform_sky() {
    let layered = |metal, roughness, ior, clearcoat| {
        Finish::Layered {
            color: Vec3::ONE,
            metal,
            roughness,
            ior,
            specular: 1.0,
            specular_color: Vec3::ONE,
            clearcoat,
            sheen: Vec4::ZERO,
            through: Vec4::ZERO,
        }
        .material()
    };
    let glassy = |finish: Finish| Material {
        clearcoat: Some(Clearcoat {
            roughness: 0.3,
            ..Clearcoat::default()
        }),
        ..finish.material()
    };
    let solid = glassy(Finish::Glass {
        color: Vec3::ONE,
        roughness: 0.4,
        ior: 1.5,
        absorbs: None,
    });
    let pane = glassy(Finish::Pane {
        color: Vec3::ONE,
        roughness: 0.4,
        ior: 1.5,
    });
    vanish_in_a_uniform_sky(&[
        ("car paint", layered(1.0, 0.4, 1.5, [1.0, 0.05]), 6, 0.002),
        ("lacquer", layered(0.0, 0.5, 1.8, [0.6, 0.3]), 6, 0.006),
        ("coated glass", solid, 6, 0.002),
        ("a coated pane", pane, 1, 0.002),
    ]);
}

/// White cloth vanishes in a uniform sky, paths traced ([`vanish_in_a_uniform_sky`]).
///
/// - Lambertian linen under a white sheen loses none of it, whatever the sheen's color: what it
///   doesn't reflect goes on to what's below, and that shares it out whole (shaders/cloth.slang's
///   `sheen_through`).
/// - White velvet, whose dielectric reflects too, loses up to 1.6% of it.
/// - A cube of white rough glass and a pane of it keep all of it: what the sheen reflects, the
///   glass doesn't get.
/// - A white curtain loses none of it, whatever share of it comes through, and lacquered paper no
///   more than the lacquer over any dielectric does.
pub(crate) fn cloth_vanishes_in_a_uniform_sky() {
    let under = |finish: Finish, roughness: f32| Material {
        sheen: Some(Sheen {
            roughness,
            ..Sheen::default()
        }),
        ..finish.material()
    };
    let linen = Finish::Matte {
        reflectance: Vec3::ONE,
        emission: Vec3::ZERO,
    };
    let velvet = Finish::Plastic {
        color: Vec3::ONE,
        roughness: 0.5,
    };
    let glass = Finish::Glass {
        color: Vec3::ONE,
        roughness: 0.4,
        ior: 1.5,
        absorbs: None,
    };
    let pane = Finish::Pane {
        color: Vec3::ONE,
        roughness: 0.4,
        ior: 1.5,
    };
    let through = |finish: Finish, factor: f32| Material {
        translucency: Some(Translucency {
            factor,
            ..Translucency::default()
        }),
        ..finish.material()
    };
    let lacquered = Material {
        clearcoat: Some(Clearcoat {
            factor: 0.6,
            roughness: 0.3,
            ..Clearcoat::default()
        }),
        ..through(velvet, 0.6)
    };
    vanish_in_a_uniform_sky(&[
        ("a curtain", through(velvet, 0.3), 1, 0.002),
        ("lacquered paper", lacquered, 6, 0.006),
        ("linen", under(linen, 0.3), 6, 0.002),
        ("velvet", under(velvet, 0.7), 6, 0.016),
        ("glass under a sheen", under(glass, 0.6), 6, 0.002),
        ("a pane under a sheen", under(pane, 0.6), 1, 0.002),
    ]);
}

/// What lies below a sheen reflects alike either way, and gives off what the sheen passes, paths
/// traced.
///
/// A white dielectric floor lies under a sheen whose color has no green, so its green is only
/// what's below the sheen. Lit by the sun from one way and seen from another, then the other way
/// round, its green over the sun's cosine is the same within 0.5%. Layered as Cycles does it, by
/// what the sheen passes toward the view alone, the ways would be 20% apart and up.
///
/// A sheen's textures scale its factors, the color by one's sRGB red, green and blue and the
/// roughness by the other's alpha: under the sun, each channel's light is within 0.5% of that of a
/// sheen whose factors are those products.
///
/// A black floor under a white sheen shows E of a uniform sky, the sheen's albedo toward the view.
/// The same floor giving off light, in the dark, shows 1 less E of it, within 0.2%.
pub(crate) fn a_sheen_shares_light_alike_either_way() {
    const SIZE: u32 = 16;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let sheen = |color: Vec3| {
        Some(Sheen {
            color,
            roughness: 0.4,
            ..Sheen::default()
        })
    };
    let below = Material {
        workflow: metallic(0.0, 0.5),
        sheen: sheen(Vec3::X),
        ..Material::default()
    };
    let [textured, scaled] = textured_sheen(&mut stores).map(|sheen| Material {
        sheen: Some(sheen),
        ..below
    });
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        sheen: sheen(Vec3::ONE),
        ..Material::default()
    };
    let glowing = Material {
        emissive: Vec3::splat(0.5),
        ..black
    };
    let [below, textured, scaled, black, glowing] =
        [below, textured, scaled, black, glowing].map(|material| {
            let material = stores.materials.add(&material);
            let floor =
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
            let mut draws = Draws::default();
            draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
            draws
        });
    let viewport = filling([SIZE, SIZE]);
    // The floor's mean light seen from a cosine of `cosine` to it.
    let mut seen = |stores: &mut Stores, draws: &Draws, cosine: f32, paths: u32| {
        let elevation = math::libm::asinf(cosine);
        let toward = Vec3::new(0.0, cosine, math::libm::cosf(elevation));
        let viewpoint = Viewpoint {
            position: (toward * 10.0).as_dvec3(),
            rotation: Quat::from_rotation_x(-elevation),
            projection: Projection::Orthographic {
                height: 0.5,
                near: 0.1,
                far: 30.0,
            },
        };
        settle(&mut renderer, stores, viewport, viewpoint, draws);
        let view = (viewport, viewpoint, draws);
        let light = traced_light(&mut renderer, stores, view, paths, 0);
        light.iter().sum::<Vec3>() / light.len() as f32
    };
    for (one, other) in [(0.15, 0.9), (0.3, 1.0), (0.2, 0.5)] {
        let [there, back] = [(one, other), (other, one)].map(|(cosine, lit): (f32, f32)| {
            let across = (1.0 - lit * lit).sqrt();
            let from = Vec3::new(
                across * math::libm::sinf(2.0),
                lit,
                across * math::libm::cosf(2.0),
            );
            stores.lights = vec![sun(-from, None)];
            seen(&mut stores, &below, cosine, 64) / lit
        });
        println!("seen at {one} and lit at {other}: {there}, the other way round {back}");
        assert!(there.y > 0.0 && (there.y / back.y - 1.0).abs() < 0.005);
    }
    stores.lights = vec![sun(Vec3::new(-0.5, -0.4, 0.6), None)];
    let [textured, scaled] = [&textured, &scaled].map(|draws| seen(&mut stores, draws, 0.3, 64));
    println!("a sheen of textures shows {textured}, of their factors {scaled}");
    assert!(
        (textured / scaled - 1.0).abs().max_element() < 0.005,
        "a sheen of textures shows {textured}, of their factors {scaled}"
    );
    stores.lights.clear();
    for cosine in [0.1, 0.4, 0.7] {
        stores.sky = None;
        let passed = seen(&mut stores, &glowing, cosine, 64).x / 0.5;
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.5; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let reflected = seen(&mut stores, &black, cosine, 4096).x / 0.5;
        println!("at {cosine}, a sheen reflects {reflected} and passes {passed}");
        assert!(reflected > 0.01 && (reflected + passed - 1.0).abs() < 0.002);
    }
    shut_down(renderer);
}

/// A sheen whose textures scale its factors, no two of their channels alike, then one of the factors
/// that makes.
fn textured_sheen(stores: &mut Stores) -> [Sheen; 2] {
    const COLOR: [u8; 4] = [188, 240, 137, 99];
    const ROUGHNESS: [u8; 4] = [64, 120, 200, 204];
    let mut sampled = |name: &str, texel: [u8; 4]| {
        let texels = [texel; 16];
        let texels = texels.as_flattened();
        let added = (stores.textures).add(name, [4, 4], texels, Texels::Color(Mipmaps::Averaged));
        Sampled::of(added.expect("a texture"))
    };
    let textured = Sheen {
        color: Vec3::new(0.9, 1.0, 0.8),
        color_texture: sampled("a sheen's color", COLOR),
        roughness: 0.9,
        roughness_texture: sampled("a sheen's roughness", ROUGHNESS),
    };
    let [r, g, b, _] = COLOR.map(decoded);
    let scaled = Sheen {
        color: textured.color * Vec3::new(r, g, b),
        roughness: textured.roughness * f32::from(ROUGHNESS[3]) / 255.0,
        ..Sheen::default()
    };
    [textured, scaled]
}

/// White metal under a clearcoat shows a uniform sky where a normal map turns either's normal from
/// the other's, at a glance too: within 0.5%, as clearcoat.slang shares the light out about the
/// metal's normal. Layered by the clearcoat's normal alone, the metal's bumps would show up to 1.24
/// of the sky, and the clearcoat's as little as 0.14.
pub(crate) fn clearcoats_and_normal_maps_vanish_in_a_uniform_sky() {
    const SIZE: u32 = 16;
    const SKY: f32 = 0.5;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    if renderer.gpu_name().contains("llvmpipe") {
        harness::skip("24 views' paths take too long on lavapipe");
        return;
    }
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    // Normals 20 degrees from straight out, toward the view: +X, as the square's U.
    let tilt = math::to_radians(20.0);
    let across = ((math::libm::sinf(tilt) * 0.5 + 0.5) * 255.0).round() as u8;
    let texels = [[across, 128, 255, 255]; 16];
    let normals = (stores.textures)
        .add(
            "tilted",
            [4, 4],
            texels.as_flattened(),
            Texels::Map(Map::Normal),
        )
        .expect("a map");
    let normals = Some(Sampled::of(normals));
    let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
    let corners = corners.map(|(x, y)| Vec3::new(x, y, 0.0));
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    let viewport = filling([SIZE, SIZE]);
    for roughness in [0.05, 0.2, 0.4] {
        let metal = Material {
            workflow: metallic(1.0, roughness),
            clearcoat: Some(Clearcoat::default()),
            ..Material::default()
        };
        let bumpy_metal = Material {
            normal_texture: normals,
            ..metal
        };
        let bumpy_coat = Material {
            clearcoat: Some(Clearcoat {
                normal_texture: normals,
                ..Clearcoat::default()
            }),
            ..metal
        };
        for (what, material) in [("metal's", bumpy_metal), ("clearcoat's", bumpy_coat)] {
            for cosine in [0.05, 0.1, 0.2, 0.4] {
                // From 6 away, at `cosine` to the square, which fills the view.
                let back = Vec3::new((1.0f32 - cosine * cosine).sqrt(), 0.0, cosine);
                let up = back.cross(Vec3::Y);
                let viewpoint = Viewpoint {
                    position: (back * 6.0).as_dvec3(),
                    rotation: Quat::from_mat3(&math::Mat3::from_cols(Vec3::Y, up, back)),
                    projection: Projection::Perspective {
                        fov: math::to_radians(0.4),
                        near: 0.01,
                    },
                };
                let vertices = flat([(&corners, &uvs)].into_iter());
                let mut draws = Draws::default();
                draw_triangles(&mut stores, &mut draws, what, &vertices, &material);
                settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
                let view = (viewport, viewpoint, &draws);
                let read = traced_light(&mut renderer, &mut stores, view, 256, 32);
                let shown = read.iter().map(|light| light.x).sum::<f32>() / read.len() as f32 / SKY;
                let case = format!(
                    "the {what} bumps, over roughness {roughness} at a cosine of {cosine}: \
                     {shown:.4} of the sky"
                );
                println!("{case}");
                assert!((shown - 1.0).abs() < 0.005, "{case}");
            }
        }
    }
}

/// A smooth clearcoat dims what lies below it by its Fresnel, that of IOR 1.5, where light leaves the
/// material straight ([`dims_the_light_from_below`]).
pub(crate) fn clearcoats_dim_the_light_from_below_them() {
    let coat = Some(Clearcoat::default());
    dims_the_light_from_below(Stores::default(), (coat, None), |c| {
        1.0 - fresnel_dielectric(c, 1.5)
    });
}

/// A sheen dims what lies below it by its albedo, by its color's strongest channel, where light
/// leaves the material straight ([`dims_the_light_from_below`]). Its color and roughness are
/// [`textured_sheen`]'s.
pub(crate) fn sheens_dim_the_light_from_below_them() {
    let mut stores = Stores::default();
    let [textured, scaled] = textured_sheen(&mut stores);
    let [strongest, roughness] = [scaled.color.max_element(), scaled.roughness].map(f64::from);
    dims_the_light_from_below(stores, (None, Some(textured)), |c| {
        1.0 - strongest * sheen_albedo(c, roughness)
    });
}

/// Asserts that `clearcoat` or `sheen` passes `passes` of the light that leaves what it covers
/// straight, by the cosine to it: an emitter's, seen and lighting a floor, and what a pane passes.
/// Each is within 1% of its integral, though next-event estimation finds some of the light and
/// bounces the rest, with a power heuristic between them. So each of the two ways dims it.
///
/// - A black panel giving off light of 1, seen at a cosine of 0.2 to its normal: undimmed, it shows
///   half as much again.
/// - A Lambertian floor of reflectance 0.5 lit by that panel, beside it, from cosines about as low.
/// - That floor seen from under a pane of clear glass wide as the sky, whose light is uniform.
fn dims_the_light_from_below(
    mut stores: Stores,
    (clearcoat, sheen): (Option<Clearcoat>, Option<Sheen>),
    passes: impl Fn(f64) -> f64,
) {
    const SIZE: u32 = 16;
    const PATHS: u32 = 1024;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let panel = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        emissive: Vec3::ONE,
        clearcoat,
        sheen,
        ..Material::default()
    };
    let floor = Material {
        base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    let pane = Material {
        workflow: metallic(0.0, 0.0),
        transmission: 1.0,
        double_sided: true,
        clearcoat,
        sheen,
        ..Material::default()
    };
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    // A level square of half side `half` about `at`, facing up or down.
    let square = |at: Vec3, half: f32, up: bool| {
        let mut corners = [(-1.0, 1.0), (1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)];
        if !up {
            corners.reverse();
        }
        flat(
            [(
                &corners.map(|(x, z)| at + half * Vec3::new(x, 0.0, z)),
                &uvs,
            )]
            .into_iter(),
        )
    };
    let viewport = filling([SIZE, SIZE]);
    // The light the middle of the view shows from `eye` toward `at`, of paths that light only the
    // first surface they meet.
    let mut shown = |stores: &mut Stores, draws: &Draws, eye: Vec3, at: Vec3| {
        let back = (eye - at).normalize();
        let right = Vec3::Z.cross(back).normalize();
        let viewpoint = Viewpoint {
            position: eye.as_dvec3(),
            rotation: Quat::from_mat3(&math::Mat3::from_cols(right, back.cross(right), back)),
            projection: Projection::Perspective {
                fov: math::to_radians(0.5),
                near: 0.01,
            },
        };
        settle(&mut renderer, stores, viewport, viewpoint, draws);
        let view = (viewport, viewpoint, draws);
        let read = traced_light(&mut renderer, stores, view, PATHS, 0);
        read.iter().map(|light| f64::from(light.x)).sum::<f64>() / read.len() as f64
    };
    let close = |what: &str, shown: f64, expected: f64, undimmed: f64| {
        let case = format!("{what}: {shown:.6}, {expected:.6} expected, {undimmed:.6} undimmed");
        println!("{case}");
        assert!((shown / expected - 1.0).abs() < 0.01, "{case}");
        assert!(undimmed > 1.05 * expected, "{case}");
    };

    // The panel, of side 1, faces down 0.6 over the floor. The floor is seen 2.5 beside its middle.
    const HEIGHT: f32 = 0.6;
    const BESIDE: f32 = 2.5;
    let mut draws = Draws::default();
    let vertices = square(Vec3::ZERO, 6.0, true);
    draw_triangles(&mut stores, &mut draws, "the floor", &vertices, &floor);
    let vertices = square(Vec3::new(0.0, HEIGHT, 0.0), 0.5, false);
    draw_triangles(&mut stores, &mut draws, "the panel", &vertices, &panel);
    let middle = Vec3::new(0.0, HEIGHT, 0.0);
    let below = Vec3::new((1.0f32 - 0.04).sqrt(), -0.2, 0.0) * 2.0;
    let seen = shown(&mut stores, &draws, middle + below, middle);
    close("the panel", seen, passes(0.2), 1.0);
    // The floor's light, over the panel: 0.5 / π ∫ p(c) c² / r² dA, c the cosine at either end.
    let mut lit = [0.0; 2];
    const STEPS: u32 = 64;
    for i in 0..STEPS * STEPS {
        let [x, z] = [i % STEPS, i / STEPS].map(|i| (f64::from(i) + 0.5) / f64::from(STEPS) - 0.5);
        let across = f64::from(BESIDE) - x;
        let height = f64::from(HEIGHT);
        let distance2 = across * across + z * z + height * height;
        let c = height / distance2.sqrt();
        let given = 0.5 / std::f64::consts::PI * c * c / distance2 / f64::from(STEPS * STEPS);
        lit[0] += given * passes(c);
        lit[1] += given;
    }
    let at = Vec3::new(BESIDE, 0.0, 0.0);
    let seen = shown(&mut stores, &draws, at + Vec3::new(0.5, 3.0, 0.0), at);
    close("the floor by the panel", seen, lit[0], lit[1]);

    // From between the floor and the pane, 2 over it: 2 ∫ t(c) p(c) c dc, t what the pane passes.
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let mut draws = Draws::default();
    let vertices = square(Vec3::ZERO, 6.0, true);
    draw_triangles(&mut stores, &mut draws, "the floor", &vertices, &floor);
    let vertices = square(Vec3::new(0.0, 2.0, 0.0), 400.0, true);
    draw_triangles(&mut stores, &mut draws, "the pane", &vertices, &pane);
    let mut lit = [0.0; 2];
    const COSINES: u32 = 4096;
    for i in 0..COSINES {
        let c = (f64::from(i) + 0.5) / f64::from(COSINES);
        let given = 0.5 * 2.0 * c * slab_passes(c, 1.5, DVec3::ONE).x / f64::from(COSINES);
        lit[0] += given * passes(c);
        lit[1] += given;
    }
    let seen = shown(&mut stores, &draws, Vec3::new(0.3, 1.5, 0.0), Vec3::ZERO);
    close("the floor under the pane", seen, lit[0], lit[1]);
    shut_down(renderer);
}

/// A clearcoat over a black material that reflects nothing shows what black plastic does, its own
/// coat, which Cycles holds: both are GGX of IOR 1.5, off a normal map alike. So the clearcoat's
/// normal map, and its factor and roughness from red and green, bend and weigh it as they should.
///
/// Each pixel's paths draw the same ways of both, so 64 a pixel tell them within 0.5%: under a sky
/// brighter to one side, and the sun, which only next-event estimation finds. Then a lamp and the
/// sun have sizes, which bounces off the clearcoat find too.
pub(crate) fn a_clearcoat_over_black_shows_black_plastics_own_coat() {
    const SIZE: u32 = 24;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |x, _| {
        [0.2 + 0.1 * x as f32; 3]
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let small = sun(Vec3::new(-0.6, -0.3, -1.0), None);
    let lamp = RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(-0.3, 0.4, 0.9),
        direction: Vec3::NEG_Z,
        color: Vec3::splat(0.5),
        range: None,
        shadow_distance: None,
        size: 0.15,
    };
    let sized = vec![RenderLight { size: 0.1, ..small }, lamp];
    let mut map = |name: &str, texel: [u8; 4], holds: Map| {
        let texels = [texel; 16];
        let map = (stores.textures).add(name, [4, 4], texels.as_flattened(), Texels::Map(holds));
        Sampled::of(map.expect("a map"))
    };
    // Red 0.5 and green 0.6: the clearcoat's factor, and the roughness of both.
    let surface = map("surface", [128, 153, 0, 255], Map::MetallicRoughness);
    let normals = map("tilted", [160, 110, 255, 255], Map::Normal);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    };
    let plastic = Material {
        metallic_roughness_texture: surface,
        normal_texture: Some(normals),
        normal_scale: 1.5,
        ..black
    };
    let coated = Material {
        specular: 0.0,
        clearcoat: Some(Clearcoat {
            factor: 0.75,
            texture: surface,
            roughness: 0.5,
            roughness_texture: surface,
            normal_texture: Some(normals),
            normal_scale: 1.5,
        }),
        ..black
    };
    let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
    let corners = corners.map(|(x, y)| Vec3::new(x, y, 0.0));
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    let viewpoint = Viewpoint {
        position: Vec3::new(0.0, 0.0, 2.0).as_dvec3(),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: math::to_radians(45.0),
            near: 0.01,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    let draws = [("plastic", plastic), ("coated", coated)].map(|(name, material)| {
        let vertices = flat([(&corners, &uvs)].into_iter());
        let mut draws = Draws::default();
        draw_triangles(&mut stores, &mut draws, name, &vertices, &material);
        draws
    });
    let factor = 0.75 * 128.0 / 255.0;
    for (lit, lights) in [("the sun", vec![small]), ("lights of a size", sized)] {
        stores.lights = lights;
        let [plain, over] = draws.each_ref().map(|draws| {
            settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
            let view = (viewport, viewpoint, draws);
            traced_light(&mut renderer, &mut stores, view, 64, 2)
        });
        for (i, (plain, over)) in plain.iter().zip(&over).enumerate() {
            let expected = *plain * factor;
            assert!(expected.min_element() > 0.0, "pixel {i} shows no light");
            assert!(
                (*over - expected).abs().max_element() < 0.005 * expected.max_element(),
                "pixel {i} under {lit}: {over} of a clearcoat, {expected} of the plastic's"
            );
        }
    }
}

/// Asserts that each of `cases`, its name, material and how many of a unit cube's faces it has,
/// shows the light of the uniform sky around it, paths traced.
///
/// Each pixel's standard error is the spread of 64 batches of 16 paths. Each pixel is within 6 of
/// them of the sky, past the share of it the case allows, and a half float's step, which the light
/// is read back in. The pixels whose batches differ show the finish: their mean is within 4 of its
/// standard errors and that share.
fn vanish_in_a_uniform_sky(cases: &[(&str, Material, usize, f64)]) {
    const SIZE: u32 = 48;
    const SKY: f32 = 0.5;
    const PATHS: u32 = 1_024;
    const BATCHES: u32 = 64;
    const BOUNCES: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    if renderer.gpu_name().contains("llvmpipe") {
        harness::skip("2,048 frames are too many for lavapipe");
        return;
    }
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    // A unit cube's faces about the origin, +Z's first, each counterclockwise seen from outside:
    // u × v is the way out.
    let faces: Vec<[Vec3; 4]> = [Vec3::Z, Vec3::X, Vec3::Y]
        .into_iter()
        .flat_map(|axis| {
            let (u, v) = (
                Vec3::new(axis.z, axis.x, axis.y),
                Vec3::new(axis.y, axis.z, axis.x),
            );
            [(axis, u, v), (-axis, v, u)]
                .map(|(out, u, v)| [-u - v, u - v, u + v, v - u].map(|at| (out + at) * 0.5))
        })
        .collect();
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    // Toward the origin from above the cube's corner, so three of its faces show.
    let eye = Vec3::new(1.6, 1.3, 2.0);
    let forward = -eye.normalize();
    let right = forward.cross(Vec3::Y).normalize();
    let viewpoint = Viewpoint {
        position: eye.as_dvec3(),
        rotation: Quat::from_mat3(&math::Mat3::from_cols(
            right,
            right.cross(forward),
            -forward,
        )),
        projection: Projection::Perspective {
            fov: math::to_radians(30.0),
            near: 0.01,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    let (sky, batches) = (f64::from(SKY), f64::from(BATCHES));
    // A half float's step from 0.5 to 1, 2⁻¹¹.
    let step = 1.0 / 2048.0;
    for &(what, material, count, allowed) in cases {
        let vertices = flat(faces[..count].iter().map(|corners| (corners, &uvs)));
        let mut draws = Draws::default();
        draw_triangles(&mut stores, &mut draws, what, &vertices, &material);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let view = (viewport, viewpoint, &draws);
        // Each pixel's mean so far, and the sum of its batches' squared means.
        let mut mean = vec![Vec3::ZERO; (SIZE * SIZE) as usize];
        let mut squares = vec![DVec3::ZERO; mean.len()];
        for batch in 1..=BATCHES {
            let paths = batch * (PATHS / BATCHES);
            let read = traced_light(&mut renderer, &mut stores, view, paths, BOUNCES);
            for ((now, before), squares) in read.iter().zip(&mut mean).zip(&mut squares) {
                let batch_mean = *now * batch as f32 - *before * (batch - 1) as f32;
                *squares += (batch_mean * batch_mean).as_dvec3();
                *before = *now;
            }
        }
        let (mut farthest, mut sum, mut variance, mut glass) =
            (0.0f64, DVec3::ZERO, DVec3::ZERO, 0);
        for (mean, squares) in mean.iter().zip(&squares) {
            let mean = mean.as_dvec3();
            let spread = (*squares - batches * mean * mean) / (batches - 1.0);
            let error = spread.max(DVec3::ZERO) / batches;
            let past = ((mean - sky).abs() - allowed * sky).max(DVec3::ZERO);
            let z = past / (error + step * step).powf(0.5);
            farthest = farthest.max(z.max_element());
            if spread.max_element() > 0.0 {
                sum += mean;
                variance += error;
                glass += 1;
            }
        }
        let (shown, error) = (
            sum / f64::from(glass),
            variance.powf(0.5) / f64::from(glass),
        );
        let summary = format!(
            "{glass} pixels show {:.5} ± {:.5} of the sky's {SKY}, the farthest pixel {farthest:.2} \
             standard errors off",
            shown.max_element(),
            error.max_element()
        );
        println!("{what}: {summary}");
        assert!(farthest < 6.0, "{what}: a pixel strays too far: {summary}");
        let off = ((shown - sky).abs() - 4.0 * error).max_element();
        assert!(
            off < allowed * sky,
            "{what}: its pixels stray too far: {summary}"
        );
    }
}

/// An unlit square blending at alpha 0.5 over an unlit floor, seen straight down: traced, it shows
/// what the raster blends, half its color and half the floor's, within 2% each channel, as paths
/// pass a blended surface with the chance its alpha leaves. Without blended models traced, it
/// shows the floor.
pub(crate) fn path_traced_blends_cover_as_their_alpha() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let floor = Material {
        base_color: Vec4::new(0.2, 0.5, 0.9, 1.0),
        unlit: true,
        ..Material::default()
    };
    let blended = Material {
        base_color: Vec4::new(0.9, 0.5, 0.2, 0.5),
        alpha: AlphaMode::Blend,
        unlit: true,
        ..Material::default()
    };
    let draws = square_over_a_floor(&mut stores, &floor, &blended);
    let viewpoint = looking_down(Vec3::new(0.0, 3.0, 0.0), 4.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = frame_pixels(&mut renderer);
    let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    let [raster, traced] = [&raster, &traced].map(|frame| over_and_beside(frame)[0]);
    let half = Vec3::new(0.55, 0.5, 0.55);
    assert!(
        (raster - half).abs().max_element() < 0.02,
        "the raster blends {raster}"
    );
    let off = (traced / raster - 1.0).abs().max_element();
    assert!(
        off < 0.02,
        "traced, {traced} against the raster's {raster}: {off:.3} off"
    );
}

/// The share of light `fog` lets through from `distance` along `way` (`None`: infinitely far).
///
/// It sums 100,000 midpoints in doubles. An unbounded way up ends at e^-40 of the start's density,
/// and an unbounded way down never ends. The share is at least what the fog's opacity leaves.
fn fog_through(fog: &Fog, origin: Vec3, way: Vec3, distance: Option<f32>) -> f32 {
    let (falloff, start) = (f64::from(fog.falloff), f64::from(fog.start));
    let least = 1.0 - fog.opacity;
    let end = match distance {
        Some(distance) => f64::from(distance),
        None if way.y > 0.0 => start + 40.0 / (falloff * f64::from(way.y)),
        None => return least,
    };
    if end <= start {
        return 1.0;
    }
    const STEPS: u32 = 100_000;
    let step = (end - start) / f64::from(STEPS);
    let density = |along: f64| {
        let y = f64::from(origin.y) + f64::from(way.y) * along;
        f64::from(fog.density) * math::libm::exp(-falloff * (y - f64::from(fog.height)))
    };
    let depth: f64 = (0..STEPS)
        .map(|i| density(start + (f64::from(i) + 0.5) * step) * step)
        .sum();
    (math::libm::exp(-depth) as f32).max(least)
}

/// Paths through fog find the light it scatters once from a sun as a numeric integral says, and lose
/// none to white fog under a uniform sky.
///
/// - The sun's is of paths of no bounces, over no surface and under no sky. The fog starts 2 from the
///   eye and hides at most 0.8 of what's behind it, as in the raster. Each pixel looks up from the
///   horizon, and its integral takes the light the fog lets through on the way to the sun and back.
///   A clear pane before the eye, which counts as a bounce, changes none of it.
/// - White fog scatters all it takes out. So under a sky that is alike every way, a view of it, of a
///   white square in it over a white floor and of the sky past it shows the sky's light everywhere. A
///   scattering that weighs next-event estimation and the phase function's ways to more or less than
///   1, or a shadow ray left undimmed, shows more or less.
pub(crate) fn path_traced_fog_scatters_as_its_integral_says() {
    const SIZE: u32 = 24;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let to_sun = Vec3::new(0.3, 0.5, -0.8).normalize();
    let sunlight = Vec3::new(4.0, 3.0, 2.0);
    stores.lights = vec![RenderLight {
        color: sunlight,
        ..sun(-to_sun, None)
    }];
    let fog = Fog {
        density: 0.15,
        falloff: 0.3,
        height: 0.5,
        start: 2.0,
        opacity: 0.8,
        color: Vec3::new(0.9, 0.7, 0.4),
        luminance: 0.0,
        ..Fog::default()
    };
    stores.fog = Some(fog);
    // The view's lowest pixels look 2 degrees above the horizon.
    let (eye, tilt) = (Vec3::Y, math::to_radians(22.0));
    let viewpoint = Viewpoint {
        position: eye.as_dvec3(),
        rotation: Quat::from_rotation_x(tilt),
        projection: Projection::Perspective {
            fov: math::to_radians(40.0),
            near: 0.01,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    let half = math::libm::tanf(math::to_radians(20.0));
    let scattered = |way: Vec3| -> f32 {
        const STEPS: u32 = 2_000;
        let whole = Fog {
            opacity: 1.0,
            ..fog
        };
        let past = fog_through(&whole, eye, way, None);
        // To where e^-12 of the start's density is left.
        let far = 12.0 / (fog.falloff * way.y);
        let step = far / STEPS as f32;
        let mut seen = 1.0_f64;
        let mut sum = 0.0_f64;
        for i in 0..STEPS {
            let along = fog.start + (i as f32 + 0.5) * step;
            let y = eye.y + way.y * along;
            let density = fog.density * math::libm::expf(-fog.falloff * (y - fog.height));
            let passed = math::libm::exp(-f64::from(density * step));
            let sunlit = math::libm::exp(-f64::from(density / (fog.falloff * to_sun.y)));
            sum += seen * (1.0 - passed) * sunlit;
            seen *= passed;
        }
        let capped = fog.opacity.min(1.0 - past) / (1.0 - past);
        sum as f32 * capped * henyey_greenstein(fog.anisotropy, way.dot(to_sun))
    };
    let square = model_square(&mut stores.meshes);
    let clear = Finish::Pane {
        color: Vec3::ONE,
        roughness: 0.0,
        ior: 1.0,
    };
    let clear = stores.materials.add(&clear.material());
    let pane = MeshDraw::with_material(square, clear, &stores.materials, &mut stores.shaders);
    let mut paned = Draws::default();
    let before = eye + viewpoint.rotation * Vec3::NEG_Z;
    let before =
        Mat4::from_scale_rotation_translation(Vec3::splat(4.0), viewpoint.rotation, before);
    paned.push_draw(before, &pane, 0);
    for (what, draws, bounces) in [("fog", Draws::default(), 0), ("fog past a pane", paned, 1)] {
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let view = (viewport, viewpoint, &draws);
        let light = traced_light(&mut renderer, &mut stores, view, 256, bounces);
        let (mut found, mut expected) = (Vec3::ZERO, Vec3::ZERO);
        for (at, light) in light.iter().enumerate() {
            let [x, y] = [at as u32 % SIZE, at as u32 / SIZE]
                .map(|side| (side as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0);
            let way = viewpoint.rotation * Vec3::new(x * half, -y * half, -1.0).normalize();
            let shown = fog.color * sunlight * scattered(way);
            let off = (*light / shown - 1.0).abs().max_element();
            assert!(off < 0.5, "{what}, pixel {at}: {light}, not {shown}");
            found += *light;
            expected += shown;
        }
        let off = (found / expected - 1.0).abs().max_element();
        assert!(off < 0.015, "sunlit {what}: {found} in all, not {expected}");
    }

    const SKY: f32 = 0.5;
    stores.lights.clear();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    stores.fog = Some(Fog {
        color: Vec3::ONE,
        start: 0.0,
        opacity: 1.0,
        ..fog
    });
    let white = stores.materials.add(&Material {
        workflow: Workflow::SpecularGlossiness {
            specular: Vec3::ZERO,
            glossiness: 0.0,
        },
        double_sided: true,
        ..Material::default()
    });
    let square = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let at = Mat4::from_translation(Vec3::new(0.0, 2.0, -4.0));
    draws.push_draw(at, &square, 0);
    draws.push_draw(facing_up(1_000.0, Vec3::ZERO), &square, 0);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let view = (viewport, viewpoint, &draws);
    let light = traced_light(&mut renderer, &mut stores, view, 256, 32);
    let mean = light.iter().sum::<Vec3>() / light.len() as f32;
    let farthest = (light.iter()).map(|light| (*light - SKY).abs().max_element());
    let farthest = farthest.fold(0.0, f32::max);
    assert!(
        (mean / SKY - 1.0).abs().max_element() < 0.01 && farthest < 0.2 * SKY,
        "white fog: {mean} of a sky of {SKY}, the farthest pixel {farthest} off"
    );
}

/// Henyey-Greenstein's phase function of `g` at cosine `cos`, per steradian.
fn henyey_greenstein(g: f32, cos: f32) -> f32 {
    let spread = 1.0 + g * g - 2.0 * g * cos;
    (1.0 - g * g) / (4.0 * PI * spread * math::libm::sqrtf(spread))
}

/// A rectangle of one linear color, blended by alpha, facing along `axis` at `at`, from `least` to
/// `most` on the other two axes in order.
#[derive(Clone, Copy, Debug)]
struct Patch {
    /// 1 for one facing along Y, 2 for one facing along Z.
    axis: usize,
    at: f32,
    least: Vec2,
    most: Vec2,
    color: Vec4,
}

impl Patch {
    /// One facing along Z, `side` across, its center at `center`.
    fn facing(center: Vec3, side: f32, color: Vec4) -> Self {
        let half = Vec2::splat(side / 2.0);
        Self {
            axis: 2,
            at: center.z,
            least: center.truncate() - half,
            most: center.truncate() + half,
            color,
        }
    }

    /// How far along `way` from `origin` it is, if the way meets it.
    fn met(&self, origin: Vec3, way: Vec3) -> Option<f32> {
        let along = (self.at - origin[self.axis]) / way[self.axis];
        let point = origin + way * along;
        let across = if self.axis == 2 {
            Vec2::new(point.x, point.y)
        } else {
            Vec2::new(point.x, point.z)
        };
        let inside = across.cmpge(self.least).all() && across.cmple(self.most).all();
        (along > 0.0 && inside).then_some(along)
    }
}

/// Asserts each of `pixels` shows the `patches` its way meets over the clear color, within 2 a
/// channel.
///
/// The patches are fogged by [`fog_through`] and lit by the fog's luminance and `sun`'s
/// Henyey-Greenstein lobe. `sun` holds the illuminance and the way toward the sun.
fn assert_fogged(
    frame: &[u8],
    size: [u32; 2],
    viewpoint: &Viewpoint,
    fog: &Fog,
    sun: Option<(Vec3, Vec3)>,
    patches: &[Patch],
    pixels: &[[u32; 2]],
) {
    let [width, height] = size.map(|side| side as f32);
    let world_from_clip = viewpoint.view_projection(width / height).inverse();
    let clear = Vec3::new(CLEAR[0], CLEAR[1], CLEAR[2]);
    for &[x, y] in pixels {
        let clip = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) / Vec2::new(width, height) * 2.0 - 1.0;
        let near = world_from_clip.project_point3(clip.extend(1.0));
        // From the camera, or orthographic, from its plane.
        let (origin, way) = match viewpoint.projection {
            Projection::Perspective { .. } => {
                let eye = viewpoint.position.as_vec3();
                (eye, (near - eye).normalize())
            }
            Projection::Orthographic { .. } => {
                let way = viewpoint.rotation * Vec3::NEG_Z;
                (
                    near - way * (near - viewpoint.position.as_vec3()).dot(way),
                    way,
                )
            }
        };
        let sunlight = sun.map_or(Vec3::ZERO, |(light, to_sun)| {
            light * fog.sun * henyey_greenstein(fog.anisotropy, way.dot(to_sun))
        });
        let light = fog.color * (fog.luminance + sunlight);
        let fogged = |distance: Option<f32>, color: Vec3| {
            let through = fog_through(fog, origin, way, distance);
            color * through + light * (1.0 - through)
        };
        // The farthest first.
        let mut met: Vec<(f32, Vec4)> = (patches.iter())
            .filter_map(|patch| Some((patch.met(origin, way)?, patch.color)))
            .collect();
        met.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut expected = fogged(None, clear);
        for (at, color) in met {
            expected = fogged(Some(at), color.truncate()) * color.w + expected * (1.0 - color.w);
        }
        let [r, g, b] = expected.to_array().map(encoded);
        let got = pixel_at(frame, size[0], [x, y]);
        let near = got
            .iter()
            .zip([r, g, b, 255])
            .all(|(&a, b)| a.abs_diff(b) <= 2);
        assert!(
            near,
            "pixel ({x}, {y}) shows {got:?} in {fog:?} from {viewpoint:?}, not {expected} \
             encoded, {:?}",
            [r, g, b]
        );
    }
}

/// A frame of `draws` and `canvas` in `fog`: its pixels.
#[expect(clippy::too_many_arguments, reason = "a frame's every part apart")]
fn fogged_frame(
    renderer: &mut Renderer,
    stores: &mut Stores,
    size: [u32; 2],
    viewpoint: Viewpoint,
    draws: &Draws,
    canvas: &Draws,
    fog: Fog,
    antialiasing: Antialiasing,
) -> Vec<u8> {
    let data = RenderData {
        fog: Some(fog),
        canvas,
        antialiasing,
        ..stores.data(filling(size), viewpoint, draws)
    };
    render_without_ui(renderer, data);
    frame_pixels(renderer)
}

/// Height fog dims and lights each pixel as a numeric integral says.
///
/// The fog is lit by its luminance and a sun's lobe. The cases:
///
/// - quads before and past a black wall;
/// - fog starting past the wall;
/// - looking up and down;
/// - orthographic;
/// - nothing opaque, with the canvas unfogged;
/// - antialiased;
/// - from 100 units above, at e^-100 of the floor's density.
pub(crate) fn fog_dims_and_lights_as_its_integral_says() {
    const SIZE: [u32; 2] = [64, 48];
    /// What's drawn on the engine's quad, across.
    const SIDE: f32 = 1.5;
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        unlit: true,
        ..Material::default()
    };
    let black = stores.materials.add(&black);
    let model = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
    let wall = Mat4::from_scale_rotation_translation(
        Vec3::new(60.0, 120.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(-30.0, 0.0, -10.0),
    );
    let wall_patch = Patch {
        axis: 2,
        at: -10.0,
        least: Vec2::new(-60.0, -60.0),
        most: Vec2::new(0.0, 60.0),
        color: Vec4::new(0.0, 0.0, 0.0, 1.0),
    };
    let floor = facing_up(400.0, Vec3::ZERO);
    let floor_patch = Patch {
        axis: 1,
        at: 0.0,
        least: Vec2::splat(-200.0),
        most: Vec2::splat(200.0),
        color: Vec4::new(0.0, 0.0, 0.0, 1.0),
    };
    // Every texel inside a glyph's edges, so a glyph fills its quad.
    let field = stores
        .textures
        .add("field", [4, 4], vec![255; 64], Texels::Data);
    let field = field.expect("a field");
    let quads = [
        Vec3::new(-2.0, 1.2, -6.0),
        Vec3::new(2.0, 2.6, -12.0),
        Vec3::new(3.5, 1.0, -14.0),
        Vec3::new(1.5, 0.6, -16.0),
    ];
    // The circle half transparent, so what's behind it shows how many times it's fogged.
    let colors = [
        Vec4::new(0.9, 0.2, 0.1, 1.0),
        Vec4::new(0.2, 0.8, 0.3, 0.5),
        Vec4::new(0.3, 0.4, 0.9, 1.0),
        Vec4::new(0.9, 0.8, 0.2, 1.0),
    ];
    let patches: Vec<Patch> = (quads.iter().zip(colors))
        .map(|(&at, color)| Patch::facing(at, SIDE, color))
        .collect();
    // Draws `models`, the quads and, if `particle`, a particle. The particle is born alike each
    // frame, so it draws after a frame without it.
    let drawn = |stores: &mut Stores, models: &[Mat4], particle: bool| {
        let mut draws = Draws::default();
        for &placed in models {
            draws.push_draw(placed, &model, 0);
        }
        let placed = |at: Vec3| Mat4::from_translation(at) * Mat4::from_scale(Vec3::splat(SIDE));
        let [sprite, circle, glyph, particle_color] = colors;
        let sprite = Sprite {
            color: sprite,
            ..Sprite::default()
        };
        draws.push_sprite(placed(quads[0]), sprite);
        let circle = Circle {
            color: circle,
            thickness: 1.0,
            fade: 0.0,
        };
        draws.push_circle(&mut stores.shaders, placed(quads[1]), circle);
        let glyph = Glyph {
            color: glyph,
            field,
            rect: [Vec2::ZERO, Vec2::ONE],
            range: 4.0,
            grow: 0.0,
            softness: 0.0,
            under: None,
        };
        let glyphs = std::iter::once((placed(quads[2]), glyph, 0));
        draws.extend_glyphs(&mut stores.shaders, glyphs);
        if particle {
            let at = Mat4::from_translation(quads[3]);
            let emission = Emission {
                shape: EmitterShape::Point,
                speed: [0.0; 2],
                lifetime: [10.0; 2],
                spin: [0.0; 2],
                acceleration: Vec3::ZERO,
                drag: 0.0,
                size: [SIDE; 2],
                color: [particle_color; 2],
                texture: Some(Texture::WHITE),
                cells: [1, 1],
                additive: false,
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
        }
        draws
    };
    let looking = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let draws = drawn(&mut stores, &[wall], true);
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let none = Draws::default();
    let low = Fog {
        density: 0.08,
        falloff: 0.3,
        height: 1.0,
        start: 10.5,
        opacity: 1.0,
        color: Vec3::ONE,
        luminance: 1.0,
        volume: 0.0,
        ..Fog::default()
    };
    let sunlit = Fog {
        density: 0.3,
        falloff: 0.15,
        height: 3.0,
        start: 0.0,
        opacity: 0.7,
        color: Vec3::new(1.0, 0.8, 0.6),
        luminance: 0.25,
        sun: 1.0,
        anisotropy: 0.5,
        volume: 0.0,
    };
    let to_sun = Vec3::new(1.0, 0.2, -1.0).normalize();
    let sun_light = RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: -to_sun,
        color: Vec3::splat(0.8),
        range: None,
        shadow_distance: None,
        size: 0.0,
    };
    let sunlight = Some((sun_light.color, to_sun));
    let (unaliased, taa) = (Antialiasing::None, Antialiasing::Taa);
    let grid: Vec<[u32; 2]> = [8, 30, 56]
        .into_iter()
        .flat_map(|x| [1, 10, 20, 26, 34, 46].map(|y| [x, y]))
        .collect();
    // The grid's pixels, and those `viewpoint` sees `quads`' centers at.
    let seen = |viewpoint: &Viewpoint, quads: &[Vec3]| {
        let centers = quads.iter().map(|&at| pixel_of(*viewpoint, SIZE, at));
        grid.iter().copied().chain(centers).collect::<Vec<_>>()
    };
    let mut walled = vec![wall_patch];
    walled.extend_from_slice(&patches);
    // Fog lit and thinning about alike everywhere, through a volume reaching past the wall and
    // short of the farther quads, so its froxels hold what the pixels' ways would. The sun's share
    // is 1, which the volume's light takes for no shadows.
    let even = Fog {
        density: 0.12,
        falloff: 0.05,
        start: 2.0,
        anisotropy: 0.0,
        volume: 12.0,
        ..sunlit
    };
    // Through perspective, before and after its start, then lit by the sun too, then through a
    // volume.
    let pixels = seen(&looking, &quads);
    for (fog, sun) in [(low, None), (sunlit, sunlight), (even, sunlight)] {
        stores.lights = sun.map_or(Vec::new(), |_| vec![sun_light]);
        let (renderer, stores) = (&mut renderer, &mut stores);
        let frame = fogged_frame(
            renderer, stores, SIZE, looking, &draws, &none, fog, unaliased,
        );
        assert_fogged(&frame, SIZE, &looking, &fog, sun, &walled, &pixels);
    }
    // Antialiased, at pixels away from edges.
    let flat = [[8, 10], [8, 40], [56, 5], [56, 40]];
    for _ in 0..16 {
        let (renderer, stores) = (&mut renderer, &mut stores);
        fogged_frame(renderer, stores, SIZE, looking, &draws, &none, sunlit, taa);
    }
    let frame = frame_pixels(&mut renderer);
    assert_fogged(&frame, SIZE, &looking, &sunlit, sunlight, &walled, &flat);
    // Orthographic, looking a little up out of the fog. No particle, because a particle faces the
    // view.
    let orthographic = Viewpoint {
        rotation: Quat::from_rotation_x(0.3),
        projection: Projection::Orthographic {
            height: 12.0,
            near: 0.1,
            far: 100.0,
        },
        ..looking
    };
    let draws = drawn(&mut stores, &[wall], false);
    let frame = fogged_frame(
        &mut renderer,
        &mut stores,
        SIZE,
        orthographic,
        &draws,
        &none,
        sunlit,
        unaliased,
    );
    let pixels = seen(&orthographic, &quads[..3]);
    let flat_walled = &walled[..4];
    assert_fogged(
        &frame,
        SIZE,
        &orthographic,
        &sunlit,
        sunlight,
        flat_walled,
        &pixels,
    );
    // Nothing opaque, so the fog's pass fogs only the clear color. The canvas is unfogged.
    let draws = drawn(&mut stores, &[], true);
    let mut canvas = Draws::default();
    let cornered =
        Mat4::from_translation(Vec3::new(4.0, 4.0, 0.0)) * Mat4::from_scale(Vec3::splat(6.0));
    let orange = Vec4::new(0.8, 0.5, 0.2, 1.0);
    let sprite = Sprite {
        color: orange,
        ..Sprite::default()
    };
    canvas.push_sprite(cornered, sprite);
    let frame = fogged_frame(
        &mut renderer,
        &mut stores,
        SIZE,
        looking,
        &draws,
        &canvas,
        sunlit,
        unaliased,
    );
    let pixels = seen(&looking, &quads);
    assert_fogged(&frame, SIZE, &looking, &sunlit, sunlight, &patches, &pixels);
    let [r, g, b] = orange.truncate().to_array().map(encoded);
    let corner = pixel_at(&frame, SIZE[0], [4, SIZE[1] - 5]);
    assert!(
        close(corner, [r, g, b, 255]),
        "the canvas shows {corner:?} in fog"
    );
    // From 100 units above the fog's height, looking down on a floor at it.
    stores.lights.clear();
    let above = Viewpoint {
        position: DVec3::new(0.0, 100.0, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        ..looking
    };
    let high = Fog {
        density: 0.5,
        falloff: 1.0,
        height: 0.0,
        start: 0.0,
        opacity: 1.0,
        color: Vec3::ONE,
        luminance: 1.0,
        sun: 1.0,
        anisotropy: 0.0,
        volume: 0.0,
    };
    let mut draws = Draws::default();
    draws.push_draw(floor, &model, 0);
    let frame = fogged_frame(
        &mut renderer,
        &mut stores,
        SIZE,
        above,
        &draws,
        &none,
        high,
        unaliased,
    );
    let pixels = [[32, 24], [8, 8], [56, 40]];
    assert_fogged(&frame, SIZE, &above, &high, None, &[floor_patch], &pixels);
    shut_down(renderer);
}

/// Every kind of draw that fog fogs, under a sky and a shadowing sun.
///
/// Its particles are born in [`FoggedScene::settle`]'s last frame, so later frames at the same time
/// draw alike.
struct FoggedScene {
    renderer: Renderer,
    stores: Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    /// Each with its transform and ID, the glass last.
    models: Vec<(Mat4, MeshDraw, u64)>,
}

impl FoggedScene {
    fn new(width: u32, height: u32) -> Self {
        let renderer = renderer(width, height);
        let mut stores = Stores::default();
        let [sky_width, sky_height] = [64, 32];
        let sky = sky_texture(&mut stores.textures, [sky_width, sky_height], |_, y| {
            let up = 1.0 - 2.0 * (y as f32 + 0.5) / sky_height as f32;
            if up > 0.0 {
                let pale = 1.0 - up;
                [0.25 + 0.5 * pale, 0.45 + 0.35 * pale, 0.9]
            } else {
                [0.1, 0.08, 0.06]
            }
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: -Vec3::new(0.6, 0.25, -1.0).normalize(),
            color: Vec3::new(3.0, 2.8, 2.4),
            range: None,
            shadow_distance: Some(60.0),
            size: 0.0,
        }];
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 1.2, 5.0),
            rotation: Quat::from_rotation_x(-0.08),
            projection: Projection::Perspective {
                fov: 0.9,
                near: 0.1,
            },
        };
        let viewport = filling([width, height]);
        let mut models = Vec::new();
        let mut model = |stores: &mut Stores, mesh, material: &Material, placed, id| {
            let material = stores.materials.add(material);
            let draw =
                MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders);
            models.push((placed, draw, id));
        };
        let square = model_square(&mut stores.meshes);
        let ground = Material {
            base_color: Vec4::new(0.5, 0.48, 0.45, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        };
        let floor = facing_up(80.0, Vec3::new(0.0, 0.0, -20.0));
        model(&mut stores, square, &ground, floor, 1);
        let ball = sphere(&mut stores.meshes, 0.5, 16, 32);
        let colors = [
            Vec4::new(0.8, 0.2, 0.15, 1.0),
            Vec4::new(0.2, 0.6, 0.25, 1.0),
            Vec4::new(0.2, 0.3, 0.8, 1.0),
            Vec4::new(0.85, 0.75, 0.3, 1.0),
        ];
        for i in 0..8 {
            let material = Material {
                base_color: colors[i % colors.len()],
                workflow: metallic(0.0, 0.4),
                ..Material::default()
            };
            let side = if i % 2 == 0 { -1.3 } else { 1.3 };
            let at = Mat4::from_translation(Vec3::new(side, 0.5, -3.0 * i as f32));
            model(&mut stores, ball, &material, at, 2 + i as u64);
        }
        let glass = Material {
            base_color: Vec4::new(0.6, 0.8, 1.0, 0.35),
            workflow: metallic(0.0, 0.1),
            alpha: AlphaMode::Blend,
            double_sided: true,
            ..Material::default()
        };
        let pane = Mat4::from_scale_rotation_translation(
            Vec3::new(1.2, 1.2, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.3, 0.9, 1.5),
        );
        model(&mut stores, square, &glass, pane, 20);
        Self {
            renderer,
            stores,
            viewport,
            viewpoint,
            models,
        }
    }

    /// Its models, the glass last, then the rest; the particles' births if `born`.
    fn draws(&mut self, born: bool) -> Draws {
        let stores = &mut self.stores;
        let mut draws = Draws::default();
        for (placed, draw, id) in &self.models {
            draws.push_draw(*placed, draw, *id);
        }
        draws.push_sprite(
            Mat4::from_translation(Vec3::new(-2.5, 1.5, -10.0)),
            Sprite {
                color: Vec4::new(1.0, 0.9, 0.3, 0.8),
                ..Sprite::default()
            },
        );
        let circle = Circle {
            color: Vec4::new(0.9, 0.3, 0.9, 0.9),
            ..Circle::default()
        };
        let far =
            Mat4::from_translation(Vec3::new(2.6, 1.4, -14.0)) * Mat4::from_scale(Vec3::splat(1.5));
        draws.push_circle(&mut stores.shaders, far, circle);
        let at = Mat4::from_translation(Vec3::new(-0.2, 0.2, -2.5));
        let disc = Emission {
            shape: EmitterShape::Cone {
                angle: 0.3,
                radius: 0.05,
            },
            speed: [2.0, 2.6],
            lifetime: [1.0, 1.2],
            spin: [0.0; 2],
            acceleration: Vec3::new(0.0, -3.0, 0.0),
            drag: 0.2,
            size: [0.25, 0.12],
            color: [
                Vec4::new(1.0, 0.5, 0.15, 0.9),
                Vec4::new(1.0, 0.2, 0.05, 0.0),
            ],
            texture: None,
            cells: [1, 1],
            additive: false,
            lit: false,
            stretch: 0.0,
            softness: 0.0,
        };
        let births = if born {
            Births {
                first: 0,
                count: 65,
                time: 0.0,
                every: 0.25,
                from: at,
                to: at,
                along: 0.0,
                step: 0.25 / 16.0,
            }
        } else {
            Births::none(at)
        };
        draws.push_particles(Particles {
            id: 30,
            fresh: false,
            most: 96,
            now: 16.0,
            tick: 1.0 / 64.0,
            births,
            bursts: Bursts::none(at),
            emission: disc,
        });
        draws
    }

    /// Its pixels in `fog`, its particles born in an earlier frame.
    fn render(&mut self, fog: Option<Fog>) -> Vec<u8> {
        let draws = self.draws(false);
        let data = RenderData {
            fog,
            tonemapper: Tonemapper::PbrNeutral,
            ..self.stores.data(self.viewport, self.viewpoint, &draws)
        };
        render_without_ui(&mut self.renderer, data);
        frame_pixels(&mut self.renderer)
    }

    /// Settles it, and has a frame give its particles their births.
    fn settle(&mut self) {
        let (viewport, viewpoint) = (self.viewport, self.viewpoint);
        let draws = self.draws(false);
        settle(
            &mut self.renderer,
            &mut self.stores,
            viewport,
            viewpoint,
            &draws,
        );
        let draws = self.draws(true);
        let data = self.stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut self.renderer, data);
    }
}

/// Fog of no density or opacity draws [`FoggedScene`] as no fog.
///
/// Fog of no opacity still runs the fog's pass. Fog that takes light changes the scene. The same
/// holds with ambient occlusion, with the sky fogged alike. Frames are compared 8 apart with it,
/// because a still view cycles 8 frames' noise, and 2 apart without. So each fogged frame follows
/// one without fog, and its volume starts afresh, with nothing to blend into.
pub(crate) fn fog_of_no_density_or_opacity_changes_nothing() {
    const SIZE: [u32; 2] = [96, 64];
    let mut scene = FoggedScene::new(SIZE[0], SIZE[1]);
    scene.settle();
    let thin = Fog {
        density: 0.0,
        ..Fog::default()
    };
    let clear = Fog {
        density: 0.5,
        opacity: 0.0,
        ..Fog::default()
    };
    let foggy = Fog {
        density: 0.5,
        ..Fog::default()
    };
    // The frame `apart` frames from now, in `fog`, those before it without.
    let later = |scene: &mut FoggedScene, apart: usize, fog| {
        for _ in 1..apart {
            scene.render(None);
        }
        scene.render(fog)
    };
    let mut fogged = Vec::new();
    for occlusion in [None, Some(AmbientOcclusion::default())] {
        scene.stores.ambient_occlusion = occlusion;
        let apart = if occlusion.is_some() {
            for _ in 0..128 {
                scene.render(None);
            }
            8
        } else {
            2
        };
        let without = scene.render(None);
        for (name, fog) in [("no density", thin), ("no opacity", clear)] {
            assert!(
                later(&mut scene, apart, Some(fog)) == without,
                "fog of {name} changes what's drawn, with ambient occlusion {occlusion:?}"
            );
        }
        let frame = later(&mut scene, apart, Some(foggy));
        assert!(
            frame != without,
            "fog changes nothing, with ambient occlusion {occlusion:?}"
        );
        fogged.push(frame);
    }
    for x in [10, 48, 86] {
        let [without, with] =
            [&fogged[0], &fogged[1]].map(|frame| pixel_at(frame, SIZE[0], [x, 2]));
        assert!(
            close(with, without),
            "the fogged sky shows {with:?} with ambient occlusion, {without:?} without"
        );
    }
    shut_down(scene.renderer);
}

/// [`FoggedScene`] in a low height fog against its reference image.
pub(crate) fn fogged_scenes_match_their_reference() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 112;
    let mut scene = FoggedScene::new(WIDTH, HEIGHT);
    scene.settle();
    let fog = Fog {
        density: 0.06,
        falloff: 0.5,
        height: 0.0,
        start: 0.0,
        opacity: 1.0,
        color: Vec3::ONE,
        luminance: 1.0,
        sun: 1.0,
        anisotropy: 0.65,
        volume: 0.0,
    };
    scene.render(Some(fog));
    check(scene.renderer, "fog", WIDTH, HEIGHT);
}

/// Black models in fog lit by a sun alone: a roof with a slot along the view, a floor and a wall
/// ahead, `along` the sun's way.
fn under_a_slotted_roof(stores: &mut Stores) -> Draws {
    let (mut draws, model) = a_floor_and_a_wall(stores);
    let turned = Quat::from_rotation_x(-FRAC_PI_2);
    // The roof's halves, 10 up, 2 apart, from behind the eye to past the wall.
    for x in [-10.5, 10.5] {
        let half = Vec3::new(19.0, 50.0, 1.0);
        let at = Vec3::new(x, 10.0, -20.0);
        draws.push_draw(
            Mat4::from_scale_rotation_translation(half, turned, at),
            &model,
            0,
        );
    }
    draws
}

/// `under_a_slotted_roof` without its roof: a black floor, and a black wall 30 along -Z. Their
/// model draws them, unlit.
fn a_floor_and_a_wall(stores: &mut Stores) -> (Draws, MeshDraw) {
    let square = model_square(&mut stores.meshes);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        unlit: true,
        ..Material::default()
    };
    let black = stores.materials.add(&black);
    let model = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(100.0, Vec3::new(0.0, 0.0, -20.0)), &model, 0);
    let wall = Vec3::new(0.0, 5.0, -30.0);
    let wall =
        Mat4::from_scale_rotation_translation(Vec3::new(60.0, 20.0, 1.0), Quat::IDENTITY, wall);
    draws.push_draw(wall, &model, 0);
    (draws, model)
}

/// Fog under a roof with a slot along the view, lit by a sun from above alone, takes its shadows.
///
/// The air under the slot shows brighter than the air in the roof's shade beside it. With no
/// volume, the fog takes no shadows, and the two show alike.
pub(crate) fn fog_takes_the_suns_shadows() {
    const SIZE: [u32; 2] = [96, 64];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let draws = under_a_slotted_roof(&mut stores);
    let mut sun = sun(Vec3::new(0.05, -1.0, 0.02), Some(60.0));
    sun.color = Vec3::splat(8.0);
    stores.lights = vec![sun];
    let looking = Viewpoint {
        position: DVec3::new(0.0, 4.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let none = Draws::default();
    let unaliased = Antialiasing::None;
    let mut fogged = |fog| {
        let (renderer, stores) = (&mut renderer, &mut stores);
        fogged_frame(
            renderer, stores, SIZE, looking, &draws, &none, fog, unaliased,
        )
    };
    let shafted = fogged(fog);
    let unshadowed = fogged(Fog { volume: 0.0, ..fog });
    // Along the slot, and a quarter of the view to its left, at the eye's height.
    let (slot, shade) = ([48, 32], [24, 32]);
    let [lit, dark] = [slot, shade].map(|at| pixel_at(&shafted, SIZE[0], at));
    assert!(
        dark[0] + 40 < lit[0],
        "the air under the slot shows {lit:?}, too near the shaded air's {dark:?}"
    );
    let [open, beside] = [slot, shade].map(|at| pixel_at(&unshadowed, SIZE[0], at));
    assert!(
        close(open, beside),
        "without a volume, the air under the slot shows {open:?}, unlike the air beside's \
         {beside:?}"
    );
    shut_down(renderer);
}

/// Fog lit by its luminance alone, as if by a sky, in `under_a_slotted_roof` from 4 up: its pixels
/// after `frames` frames, without the roof's halves if not `roofed`.
fn sky_lit_under_a_slotted_roof(fog: Fog, roofed: bool, frames: usize) -> Vec<u8> {
    const SIZE: [u32; 2] = [96, 64];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let draws = if roofed {
        under_a_slotted_roof(&mut stores)
    } else {
        a_floor_and_a_wall(&mut stores).0
    };
    let looking = Viewpoint {
        position: DVec3::new(0.0, 4.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let none = Draws::default();
    let mut frame = Vec::new();
    for _ in 0..frames {
        let (renderer, stores) = (&mut renderer, &mut stores);
        frame = fogged_frame(
            renderer,
            stores,
            SIZE,
            looking,
            &draws,
            &none,
            fog,
            Antialiasing::None,
        );
    }
    shut_down(renderer);
    frame
}

/// Fog under a roof takes none of the sky's light.
///
/// In one frame, the air in the roof's shade shows darker than the air under its slot, lit by the
/// fog's luminance alone. With no volume, the fog takes the whole sky's light everywhere, and the
/// two show alike.
///
/// The fog starts 3 away: nearer, the shade's pixel's way still lies under the slot, so it would
/// show air that sees the sky. The fog is dense enough that the wall's distance, which differs
/// between the two pixels, changes nothing.
pub(crate) fn fog_under_a_roof_takes_none_of_the_skys_light() {
    const WIDTH: u32 = 96;
    let fog = Fog {
        density: 0.2,
        falloff: 0.0,
        start: 3.0,
        luminance: 1.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let covered = sky_lit_under_a_slotted_roof(fog, true, 1);
    let uncovered = sky_lit_under_a_slotted_roof(Fog { volume: 0.0, ..fog }, true, 1);
    // Along the slot, and a quarter of the view to its left, at the eye's height.
    let (slot, shade) = ([48, 32], [24, 32]);
    let [open, dark] = [slot, shade].map(|at| pixel_at(&covered, WIDTH, at));
    assert!(
        u16::from(dark[0]) + 40 < u16::from(open[0]),
        "the air under the slot shows {open:?}, too near the covered air's {dark:?}"
    );
    let [open, beside] = [slot, shade].map(|at| pixel_at(&uncovered, WIDTH, at));
    assert!(
        close(open, beside),
        "without a volume, the air under the slot shows {open:?}, unlike the covered air's \
         {beside:?}"
    );
}

/// The air under a slot in a roof takes the share of the sky's light that the slot shows.
///
/// After 32 still frames, the air along the slot, in linear light, shows between half and twice
/// that share of what it shows without the roof: 2·atan(1/6)/π = 0.105, for a slot 2 wide 6 above
/// the eye. Air seen as open would show it whole.
pub(crate) fn a_slot_lets_in_less_of_the_sky_than_the_open() {
    const WIDTH: u32 = 96;
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 1.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let [slotted, open] = [true, false].map(|roofed| {
        let frame = sky_lit_under_a_slotted_roof(fog, roofed, 32);
        pixel_at(&frame, WIDTH, [48, 32])
    });
    let share = decoded(slotted[0]) / decoded(open[0]);
    let slot = 2.0 * math::libm::atanf(1.0 / 6.0) / PI;
    assert!(
        (slot / 2.0..=slot * 2.0).contains(&share),
        "the air under the slot shows {slotted:?}, {share} of the open's {open:?}, not near {slot}"
    );
}

/// Fog's shafts settle in a still view: after 32 frames, consecutive frames stay within 3 levels
/// over a full 8-frame cycle for both the sun and the sky.
///
/// The shafts' edges run along the view, so every slice of a pixel's way crosses them. Without
/// blending into the frames before, frames differ there by up to 20 levels. Reading the history at
/// the froxels' middles and averaging antithetic pairs holds both the sun and sky cases within 3
/// levels across all 8 steps (frames 32 to 40).
pub(crate) fn volumetric_fog_settles_in_a_still_view() {
    const SIZE: [u32; 2] = [96, 64];
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let mut sun = sun(Vec3::new(0.05, -1.0, 0.02), Some(60.0));
    sun.color = Vec3::splat(8.0);
    let sky_lit = Fog {
        luminance: 1.0,
        ..fog
    };
    let cases = [
        ("the sun", vec![sun], fog, 3),
        ("the sky", Vec::new(), sky_lit, 3),
    ];
    for (name, lights, fog, bound) in cases {
        let mut renderer = renderer(SIZE[0], SIZE[1]);
        let mut stores = Stores::default();
        let draws = under_a_slotted_roof(&mut stores);
        stores.lights = lights;
        let looking = Viewpoint {
            position: DVec3::new(0.0, 4.0, 0.0),
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
            ..Viewpoint::default()
        };
        settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
        let none = Draws::default();
        let frames: Vec<Vec<u8>> = (0..=40)
            .map(|_| {
                let (renderer, stores) = (&mut renderer, &mut stores);
                fogged_frame(
                    renderer,
                    stores,
                    SIZE,
                    looking,
                    &draws,
                    &none,
                    fog,
                    Antialiasing::None,
                )
            })
            .collect();
        for (number, pair) in (33..).zip(frames[32..].windows(2)) {
            let most = apart(&pair[0], &pair[1]);
            assert!(
                most <= bound,
                "lit by {name}, frame {number} differs from the one before by up to {most} levels"
            );
        }
        shut_down(renderer);
    }
}

/// Volumetric fog holds a shadow's edge in a still view without blurring across froxels or
/// flickering through their middles.
///
/// A half roof at `y = 100` over `x < 0` casts a shadow edge in the plane `x = 0`, which holds the
/// eye at `(0, 4, 0)` looking toward a black wall at `z = -30`.
///
/// - **On the froxels' sides:** looking down `-Z`, `x = 0` falls between froxel columns 5 and 6
///   (at 8 px froxels). Reprojecting history at froxel middles keeps frame 33 within 0.01 linear
///   light of frame 0 across the whole view and within 2 sRGB levels outside column 5's 5-texel
///   shadow-filter seam against pure black, instead of blurring ~30% of the lit column's light
///   into the shaded side.
/// - **Through the froxels' middles:** turned about Y so `x = 0` projects to pixel column 52 (the
///   middle of froxel column 6), antithetic pairs cancel the step across each froxel so consecutive
///   frames 32 to 40 differ by at most 1 level.
pub(crate) fn volumetric_fog_holds_a_shadows_edge_in_a_still_view() {
    const SIZE: [u32; 2] = [96, 64];
    const FOV: f32 = 1.0;
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        start: 3.0,
        luminance: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let mut sun = sun(Vec3::new(0.0, -1.0, 0.02), Some(60.0));
    sun.color = Vec3::splat(8.0);
    let build = |stores: &mut Stores| {
        let square = model_square(&mut stores.meshes);
        let black = Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            unlit: true,
            ..Material::default()
        };
        let black = stores.materials.add(&black);
        let model = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        // Black wall at z = -30, wide and tall enough to cover the whole view in both cases.
        let wall = Mat4::from_scale_rotation_translation(
            Vec3::new(80.0, 44.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 4.0, -30.0),
        );
        draws.push_draw(wall, &model, 0);
        // Half roof at y = 100 over x < 0, from behind the eye past the wall, above the volume.
        let roof = Mat4::from_scale_rotation_translation(
            Vec3::new(60.0, 90.0, 1.0),
            Quat::from_rotation_x(-FRAC_PI_2),
            Vec3::new(-30.0, 100.0, -30.0),
        );
        draws.push_draw(roof, &model, 0);
        draws
    };
    let run = |rotation: Quat, count: usize| {
        let mut renderer = renderer(SIZE[0], SIZE[1]);
        let mut stores = Stores::default();
        let draws = build(&mut stores);
        stores.lights = vec![sun];
        let looking = Viewpoint {
            position: DVec3::new(0.0, 4.0, 0.0),
            rotation,
            projection: Projection::Perspective {
                fov: FOV,
                near: 0.1,
            },
        };
        settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
        let none = Draws::default();
        let frames: Vec<Vec<u8>> = (0..count)
            .map(|_| {
                let (renderer, stores) = (&mut renderer, &mut stores);
                fogged_frame(
                    renderer,
                    stores,
                    SIZE,
                    looking,
                    &draws,
                    &none,
                    fog,
                    Antialiasing::None,
                )
            })
            .collect();
        shut_down(renderer);
        frames
    };

    // Case 1: on the froxels' sides (between froxel columns 5 and 6 at 8 px froxels).
    let frames = run(Quat::IDENTITY, 34);
    let lit = pixel_at(&frames[0], SIZE[0], [72, 32]);
    let dark = pixel_at(&frames[0], SIZE[0], [24, 32]);
    assert!(
        lit[0] >= 150 && dark[0] <= 2,
        "case 1 frame 0: expected lit >= 150 and dark <= 2, got lit {lit:?}, dark {dark:?}"
    );
    let mut max_linear = 0.0f32;
    let mut max_away = 0u8;
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            let a = pixel_at(&frames[0], SIZE[0], [x, y]);
            let b = pixel_at(&frames[33], SIZE[0], [x, y]);
            for (&ca, &cb) in a[..3].iter().zip(&b[..3]) {
                let lin = (decoded(ca) - decoded(cb)).abs();
                max_linear = max_linear.max(lin);
                // Outside froxel column 5's 5-texel PCF penumbra against pure black (where sRGB's
                // 12.92x toe turns ~0.002 linear bleed into several 8-bit levels).
                if !(36..48).contains(&x) {
                    max_away = max_away.max(ca.abs_diff(cb));
                }
            }
        }
    }
    let max_all = apart(&frames[0], &frames[33]);
    assert!(
        max_linear <= 0.01 && max_away <= 2 && max_all <= 12,
        "edge on froxels' sides: frame 33 drifted from frame 0 by {max_linear:.4} linear, \
         {max_away} sRGB levels away from column 5, {max_all} levels overall"
    );

    // Case 2: through the froxels' middles (x = 0 at pixel column 52, middle of froxel column 6).
    let aspect = SIZE[0] as f32 / SIZE[1] as f32;
    let yaw = math::libm::atanf((aspect / 12.0) * math::libm::tanf(FOV / 2.0));
    let rotation = Quat::from_rotation_y(yaw);
    let turned = Viewpoint {
        position: DVec3::new(0.0, 4.0, 0.0),
        rotation,
        projection: Projection::Perspective {
            fov: FOV,
            near: 0.1,
        },
    };
    let clip = turned
        .view_projection(aspect)
        .project_point3(Vec3::new(0.0, 4.0, -30.0));
    let edge_x = (clip.x * 0.5 + 0.5) * SIZE[0] as f32;
    assert!(
        (edge_x - 52.0).abs() < 1e-4,
        "shadow edge x = 0 projected to column {edge_x}, not 52"
    );
    let frames = run(rotation, 41);
    let lit = pixel_at(&frames[0], SIZE[0], [88, 32]);
    let dark = pixel_at(&frames[0], SIZE[0], [8, 32]);
    assert!(
        lit[0] >= 150 && dark[0] <= 2,
        "case 2 frame 0: expected lit >= 150 and dark <= 2, got lit {lit:?}, dark {dark:?}"
    );
    for (number, pair) in (33..).zip(frames[32..].windows(2)) {
        let most = apart(&pair[0], &pair[1]);
        assert!(
            most <= 1,
            "edge through froxels' middles: frame {number} differs from the one before by up to \
             {most} levels"
        );
    }
}

/// A tool's viewport turning shows what a camera turning shows: the fog's volume and ambient
/// occlusion keep their histories through the viewport's cuts, as TAA does.
///
/// [`FoggedScene`] turns a little each frame, in a fog with a volume or under ambient occlusion.
/// Seen from the viewport, which cuts with every move, its last frame matches the camera's. Cut to
/// each frame from the camera, it differs, because both histories go.
pub(crate) fn the_viewport_turning_keeps_the_fog_and_occlusion_histories() {
    const SIZE: [u32; 2] = [96, 64];
    const FRAMES: usize = 16;
    let fog = Fog {
        density: 0.06,
        falloff: 0.5,
        luminance: 1.0,
        ..Fog::default()
    };
    // The turn's last frame, each frame cut to or not, from the viewport or not.
    let turned = |fog: Option<Fog>, occlusion, cut: bool, from_viewport: bool| {
        let mut scene = FoggedScene::new(SIZE[0], SIZE[1]);
        scene.stores.ambient_occlusion = occlusion;
        scene.settle();
        let draws = scene.draws(false);
        let start = scene.viewpoint;
        for frame in 0..FRAMES {
            let viewpoint = Viewpoint {
                rotation: Quat::from_rotation_y(0.01 * frame as f32) * start.rotation,
                ..start
            };
            let data = RenderData {
                fog,
                cut,
                from_viewport,
                ..scene.stores.data(scene.viewport, viewpoint, &draws)
            };
            render_without_ui(&mut scene.renderer, data);
        }
        let pixels = frame_pixels(&mut scene.renderer);
        shut_down(scene.renderer);
        pixels
    };
    let cases = [
        ("the fog's volume", Some(fog), None),
        ("ambient occlusion", None, Some(AmbientOcclusion::default())),
    ];
    for (name, fog, occlusion) in cases {
        let moved = turned(fog, occlusion, false, false);
        assert!(
            turned(fog, occlusion, true, true) == moved,
            "{name} forgets its history as the viewport turns"
        );
        assert!(
            turned(fog, occlusion, true, false) != moved,
            "{name} turns alike when cut to, so the test tests nothing"
        );
    }
}

/// A lamp in fog in the dark lights the air round it.
///
/// The air the lamp is seen through shows brighter than the air a quarter of the view aside. With
/// no volume, lamps light no fog, and the two show alike. The light the volume keeps follows the
/// exposure in the frame it changes.
pub(crate) fn lamps_light_the_fog_round_them() {
    const SIZE: [u32; 2] = [96, 64];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        unlit: true,
        ..Material::default()
    };
    let black = stores.materials.add(&black);
    let model = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let wall = Vec3::new(0.0, 2.0, -20.0);
    let wall =
        Mat4::from_scale_rotation_translation(Vec3::new(80.0, 60.0, 1.0), Quat::IDENTITY, wall);
    draws.push_draw(wall, &model, 0);
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(0.0, 2.0, -8.0),
        direction: Vec3::NEG_Z,
        color: Vec3::splat(40.0),
        range: Some(8.0),
        shadow_distance: None,
        size: 0.0,
    }];
    let looking = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let none = Draws::default();
    let mut fogged = |fog| {
        let (renderer, stores) = (&mut renderer, &mut stores);
        fogged_frame(
            renderer,
            stores,
            SIZE,
            looking,
            &draws,
            &none,
            fog,
            Antialiasing::None,
        )
    };
    let lit = fogged(fog);
    let unlit = fogged(Fog { volume: 0.0, ..fog });
    let (through, aside) = ([48, 32], [24, 32]);
    let [near, far] = [through, aside].map(|at| pixel_at(&lit, SIZE[0], at));
    assert!(
        far[0] + 40 < near[0],
        "the air through the lamp shows {near:?}, too near the air aside's {far:?}"
    );
    let [near, far] = [through, aside].map(|at| pixel_at(&unlit, SIZE[0], at));
    assert!(
        close(near, far),
        "without a volume, the air through the lamp shows {near:?}, unlike the air aside's {far:?}"
    );
    renderer.read_light(true);
    let mut exposed = |exposure, frames| {
        for _ in 0..frames {
            let data = RenderData {
                fog: Some(fog),
                exposure,
                ..stores.data(filling(SIZE), looking, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        light_read(&renderer)[(through[1] * SIZE[0] + through[0]) as usize].x
    };
    let (before, after) = (exposed(1.0, 24), exposed(0.125, 1));
    let kept = after / before;
    assert!(
        (kept / 0.125 - 1.0).abs() < 0.1,
        "3 stops down, the fog shows {kept} of its light, not an eighth"
    );
    shut_down(renderer);
}

/// A sprite just before a wall, of its color, fogs as the wall behind it does.
///
/// Within the volume, the sun lights the fog though its share is 0, which only the closed form
/// takes. So a sprite fogged by the closed form would show darker than the wall beside it.
pub(crate) fn a_sprite_fogs_as_what_is_behind_it() {
    const SIZE: [u32; 2] = [64, 48];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let gray = Material {
        base_color: Vec4::new(0.3, 0.3, 0.3, 1.0),
        unlit: true,
        ..Material::default()
    };
    let gray = stores.materials.add(&gray);
    let model = MeshDraw::with_material(square, gray, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let wall = Vec3::new(0.0, 2.0, -12.0);
    let wall =
        Mat4::from_scale_rotation_translation(Vec3::new(40.0, 30.0, 1.0), Quat::IDENTITY, wall);
    draws.push_draw(wall, &model, 0);
    let sprite = Sprite {
        color: Vec4::new(0.3, 0.3, 0.3, 1.0),
        ..Sprite::default()
    };
    let placed =
        Mat4::from_translation(Vec3::new(0.0, 2.0, -11.95)) * Mat4::from_scale(Vec3::splat(3.0));
    draws.push_sprite(placed, sprite);
    let mut sun = sun(Vec3::new(1.0, -0.5, -1.0), None);
    sun.color = Vec3::splat(8.0);
    stores.lights = vec![sun];
    let looking = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let fog = Fog {
        density: 0.08,
        falloff: 0.0,
        luminance: 0.1,
        sun: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let none = Draws::default();
    let (renderer_, stores_) = (&mut renderer, &mut stores);
    let frame = fogged_frame(
        renderer_,
        stores_,
        SIZE,
        looking,
        &draws,
        &none,
        fog,
        Antialiasing::None,
    );
    // The sprite's middle, and the wall a little left of its edge, which is 8 pixels away.
    let [sprite, wall] = [[32, 24], [20, 24]].map(|at| pixel_at(&frame, SIZE[0], at));
    let unfogged = encoded(0.3);
    assert!(
        wall[0] > unfogged + 20,
        "the wall shows {wall:?}, too near its unfogged {unfogged}: the sun doesn't light the fog"
    );
    assert!(
        sprite.iter().zip(wall).all(|(&a, b)| a.abs_diff(b) <= 3),
        "the sprite shows {sprite:?}, unlike the wall behind's {wall:?}"
    );
    shut_down(renderer);
}

/// A unit cube's six faces about `center` with half-extent `half`, wound counterclockwise outside.
fn cube_faces(center: Vec3, half: f32) -> Vec<[Vec3; 4]> {
    [Vec3::Z, Vec3::X, Vec3::Y]
        .into_iter()
        .flat_map(|axis| {
            let (u, v) = (
                Vec3::new(axis.z, axis.x, axis.y),
                Vec3::new(axis.y, axis.z, axis.x),
            );
            [(axis, u, v), (-axis, v, u)].map(|(out, u, v)| {
                [-u - v, u - v, u + v, v - u].map(|at| center + (out + at) * half)
            })
        })
        .collect()
}

/// Rough solid glass at IOR 1 vanishes cleanly in a uniform sky without producing NaN or black.
pub(crate) fn rough_solid_glass_at_ior_one_vanishes_without_nan() {
    const SIZE: u32 = 32;
    const SKY: f32 = 0.5;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    let faces = cube_faces(Vec3::ZERO, 0.5);
    let vertices = flat(faces.iter().map(|corners| (corners, &uvs)));
    let glass = Finish::Glass {
        color: Vec3::ONE,
        roughness: 0.5,
        ior: 1.0,
        absorbs: None,
    };
    let mut draws = Draws::default();
    draw_triangles(
        &mut stores,
        &mut draws,
        "ior1 cube",
        &vertices,
        &glass.material(),
    );
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 3.0),
        projection: Projection::Perspective {
            fov: math::to_radians(30.0),
            near: 0.05,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let light = traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        16,
        8,
    );
    for (i, pixel) in light.iter().enumerate() {
        assert!(pixel.is_finite(), "pixel {i} is non-finite: {pixel}");
        let off = (*pixel - Vec3::splat(SKY)).abs().max_element();
        assert!(
            off < 0.02,
            "pixel {i} shows {pixel}, expected uniform sky {SKY} (off {off:.4})"
        );
    }
    shut_down(renderer);
}

/// Normal-mapped rough glass starts transmitted shadow rays from its far side (`l.z < 0`), so a
/// front-side directional light behind the tilted shading normal cannot leak through the pane. Nor
/// does it by a bounce off a clearcoat, whose normal is the vertices': the pane shows the clearcoat's
/// light alone, as a black one does.
pub(crate) fn normal_mapped_rough_glass_does_not_leak_front_light() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    // Tilt the shading normal strongly toward +X (~64 deg) while vertex normals stay near +Z
    // (slightly curved across the quad so `at.flat` is false and normal-mapped refraction runs).
    let pixels = [[242, 128, 255, 255]; 16];
    let normal_map = stores
        .textures
        .add(
            "tilted glass",
            [4, 4],
            pixels.as_flattened(),
            Texels::Map(Map::Normal),
        )
        .expect("a normal map");
    let left_n = Vec3::new(-0.05, 0.0, 1.0).normalize();
    let right_n = Vec3::new(0.05, 0.0, 1.0).normalize();
    let vertices = [
        ModelVertex {
            position: Vec3::new(-2.0, -2.0, 0.0),
            uv: Vec2::new(0.0, 1.0),
            color: Vec4::ONE,
            normal: left_n,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        },
        ModelVertex {
            position: Vec3::new(2.0, -2.0, 0.0),
            uv: Vec2::new(1.0, 1.0),
            color: Vec4::ONE,
            normal: right_n,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        },
        ModelVertex {
            position: Vec3::new(2.0, 2.0, 0.0),
            uv: Vec2::new(1.0, 0.0),
            color: Vec4::ONE,
            normal: right_n,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        },
        ModelVertex {
            position: Vec3::new(-2.0, -2.0, 0.0),
            uv: Vec2::new(0.0, 1.0),
            color: Vec4::ONE,
            normal: left_n,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        },
        ModelVertex {
            position: Vec3::new(2.0, 2.0, 0.0),
            uv: Vec2::new(1.0, 0.0),
            color: Vec4::ONE,
            normal: right_n,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        },
        ModelVertex {
            position: Vec3::new(-2.0, 2.0, 0.0),
            uv: Vec2::new(0.0, 0.0),
            color: Vec4::ONE,
            normal: left_n,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        },
    ];
    let pane = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 0.5),
        transmission: 1.0,
        ior: 1.5,
        double_sided: false,
        normal_texture: Some(Sampled::of(normal_map)),
        ..Material::default()
    };
    let mut draws = Draws::default();
    draw_triangles(&mut stores, &mut draws, "bumped pane", &vertices, &pane);
    // Light arrives from `to_light = (-0.85, 0, +0.53)`: above vertex normal (+Z), but behind the
    // +X-tilted shading normal (`l.z < 0`), so only transmission applies and must shadow-test from
    // the pane's far (-Z) side, where the rough pane blocks it.
    let to_light = Vec3::new(-0.85, 0.0, 0.53).normalize();
    stores.lights = vec![RenderLight {
        color: Vec3::splat(20.0),
        ..sun(-to_light, None)
    }];
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.1,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // 0 bounces tests next-event estimation alone.
    let light = traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        16,
        0,
    );
    let max_light = light
        .iter()
        .map(|p| {
            assert!(p.is_finite(), "non-finite pixel: {p}");
            p.max_element()
        })
        .fold(0.0f32, f32::max);
    assert!(
        max_light < 0.01,
        "front light leaked through normal-mapped rough glass: max {max_light}"
    );

    // A clearcoat's bounce finds a sunlit wall there. Behind the pane is a black one.
    let square = model_square(&mut stores.meshes);
    let [wall, back] = [0.8, 0.0].map(|color| {
        let material = stores.materials.add(&Material {
            base_color: Vec4::new(color, color, color, 1.0),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        });
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let wall_at = Mat4::from_translation(Vec3::new(-2.5, 0.0, 2.5))
        * Mat4::from_rotation_y(FRAC_PI_2)
        * Mat4::from_scale(Vec3::new(5.0, 8.0, 1.0));
    let back_at = Mat4::from_translation(Vec3::new(0.0, 0.0, -0.2))
        * Mat4::from_scale(Vec3::new(4.4, 4.4, 1.0));
    stores.lights = vec![RenderLight {
        color: Vec3::splat(20.0),
        ..sun(Vec3::new(-0.97, 0.0, 0.24), None)
    }];
    let coated = |transmission: f32| Material {
        base_color: Vec4::new(transmission, transmission, transmission, 1.0),
        workflow: metallic(0.0, 1.0),
        transmission,
        clearcoat: Some(Clearcoat {
            roughness: 0.6,
            ..Clearcoat::default()
        }),
        ..pane
    };
    let [glass, black] = [1.0, 0.0].map(|transmission| {
        let mut draws = Draws::default();
        let name = format!("coated pane {transmission}");
        let pane = coated(transmission);
        draw_triangles(&mut stores, &mut draws, &name, &vertices, &pane);
        draws.push_draw(wall_at, &wall, 0);
        draws.push_draw(back_at, &back, 0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let view = (viewport, viewpoint, &draws);
        let light = traced_light(&mut renderer, &mut stores, view, 256, 1);
        light.iter().map(|pixel| pixel.y).sum::<f32>() / light.len() as f32
    });
    println!("under a clearcoat, front light shows {glass} on glass and {black} on black");
    assert!(
        black > 0.0 && (glass / black - 1.0).abs() < 0.05,
        "under a clearcoat, front light shows {glass} on glass and {black} on black"
    );
    shut_down(renderer);
}

/// Nested solid glass restores the outer medium's absorption on exiting the inner volume and uses
/// relative IOR (`eta = 1.0`) across matched-index boundaries.
pub(crate) fn nested_solid_glass_preserves_outer_absorption_and_relative_ior() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    let outer_faces = cube_faces(Vec3::ZERO, 1.0);
    let inner_faces = cube_faces(Vec3::ZERO, 0.3);
    // Outer cube absorbs red strongly (`-ln(e^-2) = 2.0` per meter) and passes green/blue; inner
    // cube has the same IOR (1.5) and no absorption.
    let outer = Finish::Glass {
        color: Vec3::ONE,
        roughness: 0.0,
        ior: 1.5,
        absorbs: Some((Vec3::new(math::libm::expf(-2.0), 1.0, 1.0), 1.0)),
    };
    let inner = Finish::Glass {
        color: Vec3::ONE,
        roughness: 0.0,
        ior: 1.5,
        absorbs: Some((Vec3::ONE, 1.0)),
    };
    let backdrop = Material {
        base_color: Vec4::ONE,
        unlit: true,
        double_sided: true,
        ..Material::default()
    };
    let square = model_square(&mut stores.meshes);
    let backdrop = stores.materials.add(&backdrop);
    let backdrop =
        MeshDraw::with_material(square, backdrop, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(
        Mat4::from_translation(Vec3::new(0.0, 0.0, -4.0)) * Mat4::from_scale(Vec3::splat(10.0)),
        &backdrop,
        0,
    );
    draw_triangles(
        &mut stores,
        &mut draws,
        "outer glass",
        &flat(outer_faces.iter().map(|corners| (corners, &uvs))),
        &outer.material(),
    );
    draw_triangles(
        &mut stores,
        &mut draws,
        "inner glass",
        &flat(inner_faces.iter().map(|corners| (corners, &uvs))),
        &inner.material(),
    );
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.6,
            near: 0.1,
            far: 20.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let light = traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        128,
        8,
    );
    // Average a 4x4 patch in the middle (strictly inside the inner cube's silhouette).
    let mut sum = Vec3::ZERO;
    for y in 14..18 {
        for x in 14..18 {
            let p = light[(y * SIZE + x) as usize];
            assert!(p.is_finite(), "non-finite pixel at ({x}, {y}): {p}");
            sum += p;
        }
    }
    let center = sum / 16.0;
    // Two 0.7 m outer segments absorb red by exp(-2 * 1.4) ~= 0.0608, times (1-0.04)^2 ~= 0.056.
    // Without the volume stack, exiting the inner cube loses the back half (~0.227).
    // With relative IOR 1.5/1.5 = 1.0 at the inner walls, green/blue only pay outer Fresnel (~0.92).
    assert!(
        center.x > 0.035 && center.x < 0.085,
        "nested glass red {center} should reflect both outer segments (~0.056, not ~0.227)"
    );
    assert!(
        center.y > 0.89 && center.z > 0.89,
        "nested glass green/blue {center} should suffer no inner Fresnel loss (~0.92)"
    );
    shut_down(renderer);
}

/// Glass dims a lamp of a size inside it once, whatever a path passes through on the way.
///
/// The view looks straight into a glass cube that absorbs red, at a lamp's sphere 0.6 from its near
/// face. A card of alpha 0 stands between the two. Paths pass it in two stretches, each dimmed by its
/// own length, so it must change nothing: a lamp dimmed by the whole way and again by the first
/// stretch loses half its red. Paths of no bounces find the lamp, and it again in the far face.
pub(crate) fn glass_dims_a_lamp_inside_it_once() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
    let faces = cube_faces(Vec3::ZERO, 1.0);
    let glass = Finish::Glass {
        color: Vec3::ONE,
        roughness: 0.0,
        ior: 1.5,
        absorbs: Some((Vec3::new(math::libm::expf(-2.0), 1.0, 1.0), 1.0)),
    };
    let mut alone = Draws::default();
    draw_triangles(
        &mut stores,
        &mut alone,
        "glass",
        &flat(faces.iter().map(|corners| (corners, &uvs))),
        &glass.material(),
    );
    let mut behind_card = Draws::default();
    draw_triangles(
        &mut stores,
        &mut behind_card,
        "glass round a card",
        &flat(faces.iter().map(|corners| (corners, &uvs))),
        &glass.material(),
    );
    let card = stores.materials.add(&Material {
        base_color: Vec4::new(1.0, 1.0, 1.0, 0.0),
        alpha: AlphaMode::Blend,
        double_sided: true,
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let card = MeshDraw::with_material(square, card, &stores.materials, &mut stores.shaders);
    behind_card.push_draw(Mat4::from_translation(Vec3::Z * 0.6), &card, 0);
    let radius = 0.4;
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Y,
        color: Vec3::splat(3.0),
        range: None,
        shadow_distance: None,
        size: radius,
    }];
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 0.1,
            near: 0.1,
            far: 20.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    let [alone, behind_card] = [&alone, &behind_card].map(|draws| {
        settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
        let view = (viewport, viewpoint, draws);
        let light = traced_light(&mut renderer, &mut stores, view, 128, 0);
        light.iter().sum::<Vec3>() / light.len() as f32
    });
    println!("lamp in glass {alone}, behind a card {behind_card}");
    // Through the near face, which reflects 0.04, then 0.6 of glass that takes 2 a unit of red; and
    // off the far face, which reflects as much, after 2.6 of it.
    let radiance = 3.0 / (PI * radius * radius) * 0.96;
    let red = |through: f32| Vec3::new(math::libm::expf(-2.0 * through), 1.0, 1.0);
    let expected = (red(0.6) + red(2.6) * 0.04) * radiance;
    for (light, of) in [(alone, expected), (behind_card, expected)] {
        let off = (light / of - 1.0).abs().max_element();
        assert!(off < 0.01, "{light} against {of}");
    }
    shut_down(renderer);
}

/// Smooth glass reflections stay sharp at higher resolution and respect indoor DDGI probes.
///
/// First, a smooth (`roughness = 0.0`) thin pane at `256×256` mirrors a sharp black-to-white wall
/// edge: the reflected transition stays crisp within two pixels of the seam instead of blurring
/// across mip levels. Second, a clear solid glass sphere inside a closed room lit by bounce light
/// under a bright outdoor sky (`20.0`) modulates sky fallback via DDGI probes so no bright outdoor
/// sky leaks into indoor refractions or internal reflections.
pub(crate) fn smooth_glass_reflection_stays_sharp_and_respects_indoor_probes() {
    // Part 1: Sharp reflection of a vertical black/white edge on smooth glass at 256×256.
    {
        const SIZE: u32 = 256;
        let eye = Vec3::new(0.0, 2.5, 3.0);
        let forward = (Vec3::new(0.0, 0.5, -1.5) - eye).normalize();
        let right = forward.cross(Vec3::Y).normalize();
        let up = right.cross(forward);
        let viewpoint = Viewpoint {
            position: eye.as_dvec3(),
            rotation: Quat::from_mat3(&math::Mat3::from_cols(right, up, -forward)),
            projection: Projection::Perspective {
                fov: math::to_radians(50.0),
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        let mut renderer = renderer(SIZE, SIZE);
        renderer.read_light(true);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [0.1; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let unlit = |gray: f32| Material {
            base_color: Vec4::new(gray, gray, gray, 1.0),
            unlit: true,
            double_sided: true,
            ..Material::default()
        };
        let [black, white] =
            [unlit(0.0), unlit(1.0)].map(|material| stores.materials.add(&material));
        let pane = stores.materials.add(
            &Finish::Pane {
                color: Vec3::ONE,
                roughness: 0.0,
                ior: 1.5,
            }
            .material(),
        );
        let floor = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
        let dark_wall =
            MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
        let bright_wall =
            MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
        let pane = MeshDraw::with_material(square, pane, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(8.0, 8.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(-4.0, 4.6, -3.5),
            ),
            &dark_wall,
            0,
        );
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(8.0, 8.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(4.0, 4.6, -3.5),
            ),
            &bright_wall,
            0,
        );
        draws.push_draw(facing_up(4.0, Vec3::new(0.0, 0.5, -1.0)), &pane, 0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let light = light_read(&renderer);
        let [_, row] = pixel_of(viewpoint, [SIZE, SIZE], Vec3::new(0.0, 0.5, -1.0));
        let sample = |x: u32| light[(row * SIZE + x) as usize].y;
        let dark_plateau = sample(SIZE / 2 - 16);
        let bright_plateau = sample(SIZE / 2 + 16);
        let left_near = sample(SIZE / 2 - 2);
        let right_near = sample(SIZE / 2 + 1);
        assert!(
            dark_plateau < 0.005 && bright_plateau > 0.1,
            "unexpected smooth glass reflection plateaus at row {row}: dark {dark_plateau}, \
             bright {bright_plateau}"
        );
        assert!(
            left_near < 0.05 * bright_plateau && right_near > 0.95 * bright_plateau,
            "smooth glass reflection blurred across the edge at 256×256: left {left_near}, right \
             {right_near}, bright plateau {bright_plateau}"
        );
        shut_down(renderer);
    }

    // Part 2: Closed DDGI-lit room glass does not leak bright outdoor sky through `sky_toward`.
    {
        const SIZE: u32 = 64;
        let bounce_settings = Settings {
            bounce_light: true,
            ..settings(None)
        };
        let mut renderer =
            Renderer::headless_on(&harness::instance(), &bounce_settings, SIZE, SIZE)
                .expect("a renderer");
        renderer.read_light(true);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [20.0; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let box_faces = |low: Vec3, high: Vec3| -> Vec<[Vec3; 4]> {
            [Vec3::Z, Vec3::X, Vec3::Y]
                .into_iter()
                .flat_map(|axis| {
                    let (u, v) = (
                        Vec3::new(axis.z, axis.x, axis.y),
                        Vec3::new(axis.y, axis.z, axis.x),
                    );
                    [(axis, u, v), (-axis, v, u)].map(|(out, u, v)| {
                        [-u - v, u - v, u + v, v - u]
                            .map(|at| low + (out + at + Vec3::ONE) * 0.5 * (high - low))
                    })
                })
                .collect()
        };
        let uvs = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
        let wall = Material {
            base_color: Vec4::new(0.4, 0.4, 0.4, 1.0),
            workflow: metallic(0.0, 0.95),
            ..Material::default()
        };
        let lamp = Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(0.0, 1.0),
            emissive: Vec3::splat(0.5),
            ..Material::default()
        };
        let mut draws = Draws::default();
        let slabs = [
            (
                "floor",
                Vec3::new(-3.1, -0.6, -3.1),
                Vec3::new(3.1, 0.0, 3.1),
            ),
            (
                "ceiling",
                Vec3::new(-3.1, 3.0, -3.1),
                Vec3::new(3.1, 3.6, 3.1),
            ),
            (
                "back wall",
                Vec3::new(-3.1, -0.6, -3.1),
                Vec3::new(3.1, 3.6, -2.5),
            ),
            (
                "front wall",
                Vec3::new(-3.1, -0.6, 2.5),
                Vec3::new(3.1, 3.6, 3.1),
            ),
            (
                "left wall",
                Vec3::new(-3.1, -0.6, -3.1),
                Vec3::new(-2.5, 3.6, 3.1),
            ),
            (
                "right wall",
                Vec3::new(2.5, -0.6, -3.1),
                Vec3::new(3.1, 3.6, 3.1),
            ),
        ];
        for (name, low, high) in slabs {
            let vertices = flat(box_faces(low, high).iter().map(|corners| (corners, &uvs)));
            draw_triangles(&mut stores, &mut draws, name, &vertices, &wall);
        }
        let lamp_faces = box_faces(Vec3::new(-0.8, 2.85, -1.2), Vec3::new(0.8, 2.99, 0.2));
        draw_triangles(
            &mut stores,
            &mut draws,
            "ceiling lamp",
            &flat(lamp_faces.iter().map(|corners| (corners, &uvs))),
            &lamp,
        );
        let ball = sphere(&mut stores.meshes, 0.45, 20, 40);
        let glass = stores.materials.add(
            &Finish::Glass {
                color: Vec3::ONE,
                roughness: 0.0,
                ior: 1.5,
                absorbs: None,
            }
            .material(),
        );
        let ball = MeshDraw::with_material(ball, glass, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(Vec3::new(0.0, 1.5, -0.4)), &ball, 0);
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 1.5, 1.3),
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: math::to_radians(50.0),
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        // Without bounce probes, solid glass TIR / refraction falls back to the 20.0 outdoor sky.
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let unprobed = light_read(&renderer);
        let max_unprobed = unprobed
            .iter()
            .map(|p| p.max_element())
            .fold(0.0f32, f32::max);
        assert!(
            max_unprobed > 2.0,
            "expected unprobed indoor glass to sample bright sky, got max {max_unprobed}"
        );
        // With bounce probes inside the closed room, outdoor sky is occluded (`sky_vis ≈ 0`), from
        // their second frame on.
        let bounce = BounceLight { spacing: 0.5 };
        for frame in 1..=unless_lavapipe(120, 10) {
            let data = RenderData {
                bounce_light: Some(bounce),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            if frame >= 2 && !renderer.bounce_light_settling() {
                break;
            }
        }
        let probed = light_read(&renderer);
        let mut max_probed = 0.0f32;
        for (i, pixel) in probed.iter().enumerate() {
            assert!(
                pixel.is_finite() && pixel.min_element() >= 0.0,
                "indoor probed glass pixel {i} invalid: {pixel:?}"
            );
            max_probed = max_probed.max(pixel.max_element());
        }
        assert!(
            max_probed < 1.5,
            "indoor DDGI-lit glass leaked bright outdoor sky: max {max_probed} (unprobed \
             {max_unprobed})"
        );
        shut_down(renderer);
    }
}

/// Glass reflections aren't double-fogged and refracted sky through glass is properly fogged.
///
/// Part 1 renders a smooth thin glass pane reflecting a bright emissive column in dense uniform
/// height fog, asserting the reflection matches single-fogged attenuation along
/// `eye -> glass -> column` rather than double-fogged `eye -> glass` plus `eye -> column`.
/// Part 2 renders a smooth solid glass sphere and a rough thin pane side by side against a bright
/// sky in dense dark-albedo fog, asserting refracted and internally reflected sky pixels match the
/// fogged sky instead of glowing unfogged.
pub fn glass_reflections_and_refracted_sky_in_fog_match_single_fog() {
    // Part 1: Thin smooth glass reflecting a bright column in dense fog (single-fogged).
    {
        const SIZE: u32 = 96;
        let mut renderer = renderer(SIZE, SIZE);
        renderer.read_light(true);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [0.02; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let black_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            unlit: true,
            double_sided: true,
            ..Material::default()
        });
        let column_mat = stores.materials.add(&Material {
            base_color: Vec4::ZERO,
            workflow: metallic(0.0, 1.0),
            emissive: Vec3::splat(20.0),
            ..Material::default()
        });
        let pane_mat = stores.materials.add(
            &Finish::Pane {
                color: Vec3::ONE,
                roughness: 0.0,
                ior: 1.5,
            }
            .material(),
        );
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, black_mat, materials, shaders);
        let column = MeshDraw::with_material(square, column_mat, materials, shaders);
        let pane = MeshDraw::with_material(square, pane_mat, materials, shaders);

        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::new(0.0, -2.0, 0.0)), &floor, 0);
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(6.0, 4.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(0.0, 2.0, -5.0),
            ),
            &column,
            0,
        );
        draws.push_draw(facing_up(4.0, Vec3::ZERO), &pane, 0);

        let eye = Vec3::new(0.0, 2.0, 5.0);
        let forward = (Vec3::new(0.0, 0.5, -2.0) - eye).normalize();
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
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let glass_pt = Vec3::ZERO;
        let glass_px = pixel_of(viewpoint, [SIZE, SIZE], glass_pt);

        // Reference without fog: captures exact Fresnel reflection of the bright column.
        for _ in 0..2 {
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        }
        let clear_hdr = light_read(&renderer);
        let l_clear = luminance(light_mean(&clear_hdr, SIZE, glass_px, 1));
        assert!(
            l_clear > 1.0,
            "expected strong glass reflection of emissive column without fog, got {l_clear:.4}"
        );

        let density = 0.15_f32;
        let fog = Fog {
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
        for _ in 0..2 {
            let data = RenderData {
                fog: Some(fog),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let fog_hdr = light_read(&renderer);
        let l_fog = luminance(light_mean(&fog_hdr, SIZE, glass_px, 1));

        let d_eye = (glass_pt - eye).length();
        let hit_pt = Vec3::new(0.0, 2.0, -5.0);
        let d_refl = (hit_pt - glass_pt).length();
        let d_direct = (hit_pt - eye).length();
        let t_single = math::libm::expf(-density * (d_eye + d_refl));
        let expected_single = l_clear * t_single + 0.02 * (1.0 - t_single);
        let t_double = math::libm::expf(-density * (d_eye + d_direct));
        let double_fogged = l_clear * t_double + 0.02 * (1.0 - t_double);

        assert!(
            l_fog > double_fogged * 1.4 && (l_fog - expected_single).abs() < expected_single * 0.20,
            "thin glass reflection in fog was double-fogged or mismatched: got={l_fog:.4}, \
             single={expected_single:.4}, double={double_fogged:.4}, clear={l_clear:.4}"
        );
        shut_down(renderer);
    }

    // Part 2: Smooth solid glass sphere and rough thin pane over bright sky in dense fog.
    {
        const SIZE: u32 = 96;
        let mut renderer = renderer(SIZE, SIZE);
        renderer.read_light(true);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [16, 8], |_, _| [2.0; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let ball = sphere(&mut stores.meshes, 0.7, 32, 64);
        let solid_mat = stores.materials.add(
            &Finish::Glass {
                color: Vec3::ONE,
                roughness: 0.0,
                ior: 1.5,
                absorbs: None,
            }
            .material(),
        );
        let rough_pane_mat = stores.materials.add(
            &Finish::Pane {
                color: Vec3::ONE,
                roughness: 0.4,
                ior: 1.5,
            }
            .material(),
        );
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let solid_ball = MeshDraw::with_material(ball, solid_mat, materials, shaders);
        let rough_pane = MeshDraw::with_material(square, rough_pane_mat, materials, shaders);

        let sphere_center = Vec3::new(-1.2, 2.0, 0.0);
        let pane_center = Vec3::new(1.2, 2.0, 0.0);
        let mut draws = Draws::default();
        draws.push_draw(Mat4::from_translation(sphere_center), &solid_ball, 0);
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(1.4, 1.4, 1.0),
                Quat::IDENTITY,
                pane_center,
            ),
            &rough_pane,
            0,
        );

        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 2.0, 5.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let sky_px = pixel_of(viewpoint, [SIZE, SIZE], Vec3::new(0.0, 3.2, 0.0));
        let sphere_px = pixel_of(viewpoint, [SIZE, SIZE], sphere_center);
        let pane_px = pixel_of(viewpoint, [SIZE, SIZE], pane_center);

        // Without fog, both glass objects refract the bright 2.0 sky.
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let clear_hdr = light_read(&renderer);
        let clear_sphere = luminance(light_mean(&clear_hdr, SIZE, sphere_px, 1));
        let clear_pane = luminance(light_mean(&clear_hdr, SIZE, pane_px, 1));
        assert!(
            clear_sphere > 1.3 && clear_pane > 1.3,
            "expected bright refracted sky without fog: sphere={clear_sphere:.4}, \
             pane={clear_pane:.4}"
        );

        // Dense uniform fog with dark albedo (0.1 * 2.0 = 0.2): refracted sky must fog down to
        // ~0.2 instead of glowing unfogged (~1.8).
        let dense_fog = Fog {
            density: 0.5,
            falloff: 0.0,
            height: 0.0,
            start: 0.0,
            opacity: 1.0,
            color: Vec3::splat(0.1),
            luminance: 1.0,
            sun: 0.0,
            anisotropy: 0.0,
            volume: 0.0,
        };
        let data = RenderData {
            fog: Some(dense_fog),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let fog_hdr = light_read(&renderer);
        let sky_luma = luminance(light_mean(&fog_hdr, SIZE, sky_px, 1));
        let sphere_luma = luminance(light_mean(&fog_hdr, SIZE, sphere_px, 1));
        let pane_luma = luminance(light_mean(&fog_hdr, SIZE, pane_px, 1));

        // Also check the entire left half (covering the sphere's TIR/grazing rim) for unfogged sky.
        let mut sphere_max = 0.0_f32;
        for y in 0..SIZE {
            for x in 0..SIZE / 2 {
                let px = fog_hdr[(y * SIZE + x) as usize];
                assert!(
                    px.is_finite() && px.min_element() >= 0.0,
                    "invalid fogged glass pixel at [{x}, {y}]: {px:?}"
                );
                sphere_max = sphere_max.max(luminance(px));
            }
        }

        assert!(
            (sky_luma - 0.2).abs() < 0.05,
            "expected fogged sky near 0.2, got {sky_luma:.4}"
        );
        assert!(
            sphere_luma < 0.35 && (sphere_luma - sky_luma).abs() < 0.15,
            "solid glass sphere refracted unfogged sky: sphere={sphere_luma:.4}, \
             sky={sky_luma:.4}"
        );
        assert!(
            sphere_max < 0.65,
            "solid glass sphere rim/internal reflection leaked unfogged sky: \
             max={sphere_max:.4}, sky={sky_luma:.4}"
        );
        assert!(
            pane_luma < 0.35 && (pane_luma - sky_luma).abs() < 0.15,
            "rough thin glass pane refracted unfogged sky: pane={pane_luma:.4}, sky={sky_luma:.4}"
        );
        shut_down(renderer);
    }
}

/// The `"behind glass"` mip pyramid (`"behind glass 1..=6"`) is allocated only when a frame draws
/// rough glass, including same-frame `Materials::replace` transitions between smooth and rough.
pub(crate) fn behind_glass_mip_pyramid_builds_only_for_rough_glass() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.4; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let floor_mat = stores.materials.add(&Material {
        base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
        unlit: true,
        ..Material::default()
    });
    let floor = MeshDraw::with_material(square, floor_mat, &stores.materials, &mut stores.shaders);

    let smooth_pane = Material {
        workflow: metallic(0.0, 0.0),
        transmission: 0.9,
        double_sided: true,
        ..Material::default()
    };
    let smooth_solid = Material {
        workflow: metallic(0.0, 0.0),
        transmission: 0.9,
        volume: Some(Volume {
            attenuation_color: Vec3::ONE,
            attenuation_distance: f32::INFINITY,
        }),
        ..Material::default()
    };
    let rough_pane = Material {
        workflow: metallic(0.0, 0.4),
        transmission: 0.9,
        double_sided: true,
        ..Material::default()
    };
    let rough_solid = Material {
        workflow: metallic(0.0, 0.4),
        ..smooth_solid
    };

    let pane_id = stores.materials.add(&smooth_pane);
    let solid_id = stores.materials.add(&smooth_solid);
    let rough_id = stores.materials.add(&rough_pane);
    let pane_draw =
        MeshDraw::with_material(square, pane_id, &stores.materials, &mut stores.shaders);
    let solid_draw =
        MeshDraw::with_material(square, solid_id, &stores.materials, &mut stores.shaders);
    let rough_draw =
        MeshDraw::with_material(square, rough_id, &stores.materials, &mut stores.shaders);

    let make_draws = |glass: &MeshDraw| {
        let mut draws = Draws::default();
        draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
        draws.push_draw(facing_up(2.0, Vec3::new(0.0, 1.0, 0.0)), glass, 0);
        draws
    };
    let viewpoint = looking_down(Vec3::new(0.0, 3.0, 0.0), 4.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    let has_image =
        |renderer: &Renderer, name: &str| renderer.images().iter().any(|image| image.name == name);
    let render_listed = |renderer: &mut Renderer, stores: &mut Stores, draws: &Draws| {
        let data = RenderData {
            list_images: true,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    };

    // 1. Smooth thin pane (`shaders.glass()`): copies `"behind glass"` without `"behind glass 1"`.
    let pane_draws = make_draws(&pane_draw);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &pane_draws);
    render_listed(&mut renderer, &mut stores, &pane_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(!has_image(&renderer, "behind glass 1"));

    // 2. `Materials::replace` toggling smooth thin pane <-> rough thin pane (without remaking
    // `pane_draws`) must build and drop `"behind glass 1"` on the exact same frame.
    stores.materials.replace(pane_id, &rough_pane);
    render_listed(&mut renderer, &mut stores, &pane_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(
        has_image(&renderer, "behind glass 1"),
        "same-frame Materials::replace to rough thin pane must build mip pyramid"
    );

    stores.materials.replace(pane_id, &smooth_pane);
    render_listed(&mut renderer, &mut stores, &pane_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(
        !has_image(&renderer, "behind glass 1"),
        "same-frame Materials::replace back to smooth thin pane must drop mip pyramid"
    );

    // 3. Smooth solid: refracts through `"behind glass"` without building `"behind glass 1"`.
    let solid_draws = make_draws(&solid_draw);
    render_listed(&mut renderer, &mut stores, &solid_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(!has_image(&renderer, "behind glass 1"));

    // 4. Rough glass: builds `"behind glass 1"` mip pyramid.
    let rough_draws = make_draws(&rough_draw);
    render_listed(&mut renderer, &mut stores, &rough_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(has_image(&renderer, "behind glass 1"));

    // 5. `Materials::replace` toggling smooth solid <-> rough solid takes effect on the same frame.
    render_listed(&mut renderer, &mut stores, &solid_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(!has_image(&renderer, "behind glass 1"));

    stores.materials.replace(solid_id, &rough_solid);
    render_listed(&mut renderer, &mut stores, &solid_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(
        has_image(&renderer, "behind glass 1"),
        "same-frame Materials::replace to rough solid must build mip pyramid"
    );

    stores.materials.replace(solid_id, &smooth_solid);
    render_listed(&mut renderer, &mut stores, &solid_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(
        !has_image(&renderer, "behind glass 1"),
        "same-frame Materials::replace back to smooth solid must drop mip pyramid"
    );

    // 6. Retained scene thin pane beside opaque scene geometry toggles `"behind glass 1"` on the
    // same frame through run-scoped scene parameter scanning.
    let mut scene_draws = Draws::default();
    scene_draws.draw_scene();
    stores.scene.set(0, facing_up(20.0, Vec3::ZERO), &floor, 1);
    stores
        .scene
        .set(1, facing_up(2.0, Vec3::new(0.0, 1.0, 0.0)), &pane_draw, 2);
    render_listed(&mut renderer, &mut stores, &scene_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(!has_image(&renderer, "behind glass 1"));

    stores.materials.replace(pane_id, &rough_pane);
    render_listed(&mut renderer, &mut stores, &scene_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(
        has_image(&renderer, "behind glass 1"),
        "same-frame Materials::replace on retained scene thin pane must build mip pyramid"
    );

    stores.materials.replace(pane_id, &smooth_pane);
    render_listed(&mut renderer, &mut stores, &scene_draws);
    assert!(has_image(&renderer, "behind glass"));
    assert!(
        !has_image(&renderer, "behind glass 1"),
        "same-frame Materials::replace back to smooth on retained scene thin pane must drop mip pyramid"
    );

    shut_down(renderer);
}

/// Far closed-form fog past `fog.volume` carries the final slice's temporally blended sky share.
///
/// Inside a long dark covered hall (roof spanning 0..45 m along `-Z`) under a bright ambient sky
/// with volumetric fog reaching 15 m, both a near covered wall (12 m) and the far back wall
/// (35 m, past `fog.reach`) stay dark (< 0.25x the uncovered far wall's linear luminance), while
/// the uncovered control's far wall receives full sky fog.
pub(crate) fn far_fog_past_volume_reach_carries_covered_sky_share() {
    const SIZE: [u32; 2] = [96, 64];
    let fog = Fog {
        density: 0.05,
        falloff: 0.0,
        start: 0.0,
        luminance: 1.0,
        anisotropy: 0.0,
        sun: 0.0,
        volume: 15.0,
        ..Fog::default()
    };
    let render_hall = |roofed: bool| -> Vec<u8> {
        let mut renderer = renderer(SIZE[0], SIZE[1]);
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [32, 16], |_, _| [1.0; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let black = stores.materials.add(&Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            unlit: true,
            ..Material::default()
        });
        let model = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        // Floor spanning the full hall depth.
        draws.push_draw(facing_up(100.0, Vec3::new(0.0, 0.0, -20.0)), &model, 0);
        // Back wall at 35 m, far past `fog.volume` (15 m).
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(60.0, 20.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(0.0, 5.0, -35.0),
            ),
            &model,
            0,
        );
        // Near left wall at 12 m, inside `fog.volume`, visible at pixel `[20, 32]`.
        draws.push_draw(
            Mat4::from_scale_rotation_translation(
                Vec3::new(9.0, 12.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(-5.5, 5.0, -12.0),
            ),
            &model,
            0,
        );
        if roofed {
            // Solid roof at y = 13 m covering z in [-45, +5] (facing +Y for the top-down cover).
            draws.push_draw(
                Mat4::from_scale_rotation_translation(
                    Vec3::new(60.0, 50.0, 1.0),
                    Quat::from_rotation_x(-FRAC_PI_2),
                    Vec3::new(0.0, 13.0, -20.0),
                ),
                &model,
                0,
            );
        }
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 4.0, 0.0),
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
            ..Viewpoint::default()
        };
        settle(&mut renderer, &mut stores, filling(SIZE), viewpoint, &draws);
        let none = Draws::default();
        let mut frame = Vec::new();
        for _ in 0..16 {
            frame = fogged_frame(
                &mut renderer,
                &mut stores,
                SIZE,
                viewpoint,
                &draws,
                &none,
                fog,
                Antialiasing::None,
            );
        }
        shut_down(renderer);
        frame
    };

    let covered = render_hall(true);
    let uncovered = render_hall(false);
    // `[20, 32]` hits the near wall (12 m); `[48, 32]` hits the far back wall (35 m).
    let near_px = [20, 32];
    let far_px = [48, 32];
    let covered_near = decoded(pixel_at(&covered, SIZE[0], near_px)[0]);
    let covered_far = decoded(pixel_at(&covered, SIZE[0], far_px)[0]);
    let uncovered_near = decoded(pixel_at(&uncovered, SIZE[0], near_px)[0]);
    let uncovered_far = decoded(pixel_at(&uncovered, SIZE[0], far_px)[0]);
    assert!(
        uncovered_far > 0.5,
        "uncovered far wall should receive full sky fog, got {uncovered_far}"
    );
    assert!(
        uncovered_near > 0.25,
        "uncovered near wall should receive sky fog, got {uncovered_near}"
    );
    assert!(
        covered_near < 0.25 * uncovered_near,
        "covered near wall {covered_near} should stay dark against uncovered {uncovered_near}"
    );
    assert!(
        covered_far < 0.25 * uncovered_far,
        "covered far wall past fog.reach {covered_far} should stay dark (< 0.25x uncovered \
         {uncovered_far})"
    );
}
