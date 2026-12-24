//! GPU tests comparing path-traced and rasterized Cornell boxes and open skies against Cycles references.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_gpu::harness;
use gg_gpu::harness::Tests;
use gg_renderer::{
    Clearcoat, Draws, Map, Material, MeshDraw, Mipmaps, ModelVertex, Projection, RenderData,
    RenderLight, RenderLightKind, Renderer, Sampled, SkyImage, Texels, Textures, ViewMode,
    Viewpoint, Viewport, Volume, Wrap,
};

use crate::support::*;

/// The paths a pixel [`paths_traced_through_the_cornell_box_match_cycles`] traces, unless
/// `GG_CORNELL_PATHS` sets them.
const CORNELL_PATHS: u32 = 1_024;

/// The batches [`paths_traced_through_the_cornell_box_match_cycles`] reads its light back after:
/// their spread gives each pixel's standard error.
const CORNELL_BATCHES: u32 = 64;

/// The paths a pixel of each of the Cornell box's references took: 16 batches of 16,384, as
/// `tools/blender/cycles_reference.py` rendered them.
const CYCLES_PATHS: f64 = 262_144.0;

/// The Cornell boxes [`paths_traced_through_the_cornell_box_match_cycles`] traces: each one's name,
/// scene, and Cycles' renders of it.
const CORNELL_BOXES: [(&str, &str, [CyclesRender; 2]); 12] = [
    (
        "cornell_box",
        include_str!("../references/cornell_box.txt"),
        [
            (1, "cornell_box_1.pfm", "cornell_box_1_error.pfm"),
            (8, "cornell_box_8.pfm", "cornell_box_8_error.pfm"),
        ],
    ),
    (
        "cornell_box_lights",
        include_str!("../references/cornell_box_lights.txt"),
        [
            (
                1,
                "cornell_box_lights_1.pfm",
                "cornell_box_lights_1_error.pfm",
            ),
            (
                8,
                "cornell_box_lights_8.pfm",
                "cornell_box_lights_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_sized_lights",
        include_str!("../references/cornell_box_sized_lights.txt"),
        [
            (
                1,
                "cornell_box_sized_lights_1.pfm",
                "cornell_box_sized_lights_1_error.pfm",
            ),
            (
                8,
                "cornell_box_sized_lights_8.pfm",
                "cornell_box_sized_lights_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_metal",
        include_str!("../references/cornell_box_metal.txt"),
        [
            (
                1,
                "cornell_box_metal_1.pfm",
                "cornell_box_metal_1_error.pfm",
            ),
            (
                8,
                "cornell_box_metal_8.pfm",
                "cornell_box_metal_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_plastic",
        include_str!("../references/cornell_box_plastic.txt"),
        [
            (
                1,
                "cornell_box_plastic_1.pfm",
                "cornell_box_plastic_1_error.pfm",
            ),
            (
                8,
                "cornell_box_plastic_8.pfm",
                "cornell_box_plastic_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_coat",
        include_str!("../references/cornell_box_coat.txt"),
        [
            (1, "cornell_box_coat_1.pfm", "cornell_box_coat_1_error.pfm"),
            (8, "cornell_box_coat_8.pfm", "cornell_box_coat_8_error.pfm"),
        ],
    ),
    (
        "cornell_box_coat_lights",
        include_str!("../references/cornell_box_coat_lights.txt"),
        [
            (
                1,
                "cornell_box_coat_lights_1.pfm",
                "cornell_box_coat_lights_1_error.pfm",
            ),
            (
                8,
                "cornell_box_coat_lights_8.pfm",
                "cornell_box_coat_lights_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_textured",
        include_str!("../references/cornell_box_textured.txt"),
        [
            (
                1,
                "cornell_box_textured_1.pfm",
                "cornell_box_textured_1_error.pfm",
            ),
            (
                8,
                "cornell_box_textured_8.pfm",
                "cornell_box_textured_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_smooth",
        include_str!("../references/cornell_box_smooth.txt"),
        [
            (
                1,
                "cornell_box_smooth_1.pfm",
                "cornell_box_smooth_1_error.pfm",
            ),
            (
                8,
                "cornell_box_smooth_8.pfm",
                "cornell_box_smooth_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_glass",
        include_str!("../references/cornell_box_glass.txt"),
        [
            (
                1,
                "cornell_box_glass_1.pfm",
                "cornell_box_glass_1_error.pfm",
            ),
            (
                8,
                "cornell_box_glass_8.pfm",
                "cornell_box_glass_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_rough_glass",
        include_str!("../references/cornell_box_rough_glass.txt"),
        [
            (
                1,
                "cornell_box_rough_glass_1.pfm",
                "cornell_box_rough_glass_1_error.pfm",
            ),
            (
                8,
                "cornell_box_rough_glass_8.pfm",
                "cornell_box_rough_glass_8_error.pfm",
            ),
        ],
    ),
    (
        "cornell_box_thin_glass",
        include_str!("../references/cornell_box_thin_glass.txt"),
        [
            (
                1,
                "cornell_box_thin_glass_1.pfm",
                "cornell_box_thin_glass_1_error.pfm",
            ),
            (
                8,
                "cornell_box_thin_glass_8.pfm",
                "cornell_box_thin_glass_8_error.pfm",
            ),
        ],
    ),
];

/// Runs [`paths_traced_through_the_cornell_box_match_cycles`] as one test for each box, named for
/// the box and then `way`.
///
/// So a failure names its box. `--shard` deals tests in turn, so the boxes spread over the shards.
pub(crate) fn run_cornell_boxes(tests: &mut Tests, way: &str) {
    for cornell_box in CORNELL_BOXES {
        let name = format!(
            "paths_traced_through_the_cornell_box_match_cycles in {}{way}",
            cornell_box.0
        );
        tests.run(&name, || {
            paths_traced_through_the_cornell_box_match_cycles(cornell_box);
        });
    }
}

/// Paths traced through a Cornell box match Cycles' render of it, pixel by pixel.
///
/// The boxes are [`CORNELL_BOXES`]. The first is `references/cornell_box.txt`: Lambertian walls and
/// blocks lit only by the light in its ceiling, an emitter. Then it's
/// `references/cornell_box_lights.txt`, the box lit instead by three point lights and the sun, a
/// hundredfold apart, so the light each point picks changes across it. Then it's
/// `references/cornell_box_sized_lights.txt`, those lights of a size: spheres of three radii, one
/// round an opaque bulb, a spot's sphere behind a hard-edged cone, and the sun's disk, with their
/// penumbrae, and their highlights on rough silver and glossy black plastic, where next-event
/// estimation and bounces share them. Then it's `references/cornell_box_metal.txt`, its blocks
/// rough silver and gold, lit by its ceiling's light and the sun: what they scatter more than once
/// comes by Cycles' Multiscatter GGX, which gives the silver seen head-on twice the light it
/// scatters once. Then it's `references/cornell_box_plastic.txt`, its blocks black plastic, glossy
/// and rough, lit alike: the Principled BSDF's specular alone, the coat paths traced lay over a
/// dielectric's base. Then it's `references/cornell_box_textured.txt`, lit alike, its maps sampled
/// at the nearest texel: tiles on its floor, a normal map's facets on its back wall, a block whose
/// metallic and roughness come from maps, a ridged copper face, and a patterned light. Then it's
/// `references/cornell_box_smooth.txt`, its blocks three coarse smooth spheres, of chalk, of knobs
/// a normal map gives, and of brass, lit alike: their terminators, where Cycles' Geometry Offset
/// lifts shadow rays off the facets, and a normal map on interpolated tangents. Then it's
/// `references/cornell_box_glass.txt`, its blocks solids of smooth glass, lit alike: a block that
/// absorbs toward cyan, a clear sphere and an amber one of water's IOR, refracting and reflecting
/// by Fresnel, each a bounce, with the caustics only paths that bounce find. Then it's
/// `references/cornell_box_rough_glass.txt`, that glass rough: Walter's microfacets scaled as
/// Multiscatter GGX scales glass, and light reaching each point through it by shadow rays from its
/// far side. Then it's `references/cornell_box_thin_glass.txt`, thin walls of glass: a smooth
/// tinted pane, a frosted one and a floating bubble, which reflect and let through what OpenPBR's
/// slab sums, and which the camera's rays count as bounces where later rays pass a smooth wall.
/// Then it's `references/cornell_box_coat.txt`, its blocks car paint and lacquer under clearcoats
/// and a sphere of IOR 1.8, and `references/cornell_box_coat_lights.txt`, that paint and lacquer
/// under lights of a size, whose highlights the clearcoats' lobes share with next-event estimation.
/// Rough glass refracts as Cycles evaluates it ([`Renderer::trace_glass_as_cycles`]), where views
/// take the textbook BTDF, which [`rough_glass_vanishes_in_a_uniform_sky`] holds. Lights' spheres
/// light what's inside them, as Cycles' do, where views' shine outward alone, which
/// [`a_lamp_gives_its_intensity_whatever_its_bulb`] holds. Each is traced bouncing at most once,
/// then at most 8 times. Cycles rendered each with the same camera and box filter, by
/// `tools/blender/cycles_reference.py`: 16 batches of 16,384 paths a pixel, their mean `BOX_B.pfm`
/// and its standard error `BOX_B_error.pfm`, BOX the box's file and B the bounces. At once, a
/// bounce counted wrong is 14% of the light; at 8, the light of 9 bounces and more is 0.08%. The
/// engine traces [`CORNELL_PATHS`] paths a pixel and reads its light back as floats after each of
/// [`CORNELL_BATCHES`] batches, so each pixel's spread over them gives its standard error. That's
/// at least what Cycles' spread says a path of its varies by: where a pixel's light comes by rare
/// paths, as at a penumbra's end, its batches may miss them all and claim no noise. Each mean's
/// difference from Cycles', over both standard errors:
///
/// - lies within 6 at every pixel, in each channel, the engine's error there the larger of its
///   own and its 3 by 3 neighbors' mean;
/// - lies within 5 for each square of 8 pixels a side;
/// - lies within 4 for the whole image, each channel's: at 1,024 paths a pixel, a bias of 0.25%
///   fails, and of 0.04% at 65,536.
///
/// A pixel whose batches missed its rare paths reads dark and claims little noise, while its
/// neighbors, lit alike, don't all miss theirs. Roulette makes such paths, as it weighs up those it
/// keeps. At 8 bounces, on their own errors, 302 of the first box's channels read 3 below Cycles
/// and 15 above, and one 6.2 below; on their neighbors', 39 and 13, and none past 4. So a mean of
/// the pixels' differences over their errors would lean below 0 though nothing does.
///
/// `GG_CORNELL_PATHS`, a multiple of the batches, checks more closely. The test writes the
/// engine's light and each pixel's difference over the errors as PFMs, and both as PNGs, the
/// difference red where the engine's is brighter and blue where it's darker, and says where.
///
/// It skips lavapipe, where a box takes about a minute and a GPU about a second. The gates still
/// run it on a GPU, and shorter path traced tests still run on lavapipe.
fn paths_traced_through_the_cornell_box_match_cycles(cornell_box: (&str, &str, [CyclesRender; 2])) {
    traced_as_cycles(cornell_box);
}

/// The scene [`paths_traced_under_the_sky_match_cycles`] traces, and Cycles' renders of it.
const OPEN_SKY: (&str, &str, [CyclesRender; 2]) = (
    "open_sky",
    include_str!("../references/open_sky.txt"),
    [
        (1, "open_sky_1.pfm", "open_sky_1_error.pfm"),
        (8, "open_sky_8.pfm", "open_sky_8_error.pfm"),
    ],
);

/// Paths traced under an image sky match Cycles' render of it, pixel by pixel, held as
/// [`paths_traced_through_the_cornell_box_match_cycles`] holds the boxes.
///
/// The scene is `references/open_sky.txt`: open ground under a sky made in code and turned 30
/// degrees, its sun 0.8 degrees in radius in its image and 82% of the open ground's light. On the
/// ground stand a white block, a polished silver sphere, a rough gold block and a glossy black
/// one, their shadows falling toward the camera. Paths take the sky's light from its image, sun and
/// all, as Cycles' world reads it through an Environment Texture. So it fails on the image read
/// turned or filtered otherwise, on the sun lit as a light (the sphere would mirror none of it,
/// the shadows would be sharp, and only the camera's points would find it past the ground), and on
/// ways drawn toward the sky weighed wrongly against bounces. Each is traced bouncing at most once,
/// then at most 8 times, against Cycles' renders: 16 batches of 16,384 paths a pixel,
/// `open_sky_B.pfm` and `open_sky_B_error.pfm`.
///
/// It skips lavapipe, as the boxes do.
pub(crate) fn paths_traced_under_the_sky_match_cycles() {
    traced_as_cycles(OPEN_SKY);
}

/// What Cycles' Principled BSDF takes a dielectric's GGX to reflect, by which it scales what lies
/// below: its `ggx_gen_schlick_ior_s` (intern/cycles/scene/shader.tables), as Blender 5.3 holds it,
/// 32 by 32 by 32 little-endian floats. Copyright Blender Foundation, under the Apache License 2.0.
fn cycles_layers() -> Vec<f32> {
    let bytes = include_bytes!("../references/cycles_gen_schlick_ior_s.f32");
    (bytes.as_chunks::<4>().0.iter())
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect()
}

/// Paths find an image sky's sun however bright the sky: under a sky 32,768 times as bright, seen
/// at that much less exposure, the view is the same.
///
/// The open sky's sun lights 82% of its ground. Held to what a half float holds before the
/// exposure, a day's sky of 30,000 cd/m² kept none of its sun. Exact powers of two scale the light,
/// and the paths draw the same ways, so the views differ by half floats' rounding alone.
pub(crate) fn paths_traced_find_the_sun_of_a_bright_sky() {
    const BRIGHTER: f32 = 32_768.0;
    let (_, text, _) = OPEN_SKY;
    let scene = CornellBox::read(text);
    let size = [96, 64];
    let Some(mut renderer) = tracing_renderer(size[0], size[1]) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = (scene.sky.as_ref()).map(|sky| sky.image(&mut stores.textures));
    let draws = scene.draws(&mut stores, |_, finish| finish.material());
    let viewpoint = scene.viewpoint();
    let viewport = filling(size);
    let mut seen = [1.0, BRIGHTER].map(|brighter| {
        stores.sky = sky.map(|sky| SkyImage {
            luminance: brighter,
            ..sky
        });
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..200 {
            let data = RenderData {
                view_mode: Some(ViewMode::PathTraced {
                    samples: Some(4),
                    bounces: 1,
                }),
                exposure: 1.0 / brighter,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            if renderer.path_traced() == Some(4) {
                return light_read(&renderer);
            }
        }
        panic!("the paths weren't traced: {:?}", renderer.path_traced());
    });
    let [dim, bright] = &mut seen;
    let lit: f32 = dim.iter().map(|light| light.x).sum::<f32>() / dim.len() as f32;
    assert!(lit > 0.1, "the sky lights the view: {lit}");
    for (at, (dim, bright)) in dim.iter().zip(bright).enumerate() {
        let apart = (*dim - *bright).abs().max_element();
        assert!(
            apart <= dim.max_element() * 2e-3,
            "pixel {at} is {bright} under a brighter sky, {dim} else"
        );
    }
}

/// Holds paths traced through scene `text`, named `name`, to Cycles' renders of it, `references`,
/// as [`paths_traced_through_the_cornell_box_match_cycles`] says.
fn traced_as_cycles((name, text, references): (&str, &str, [CyclesRender; 2])) {
    let paths = std::env::var("GG_CORNELL_PATHS").map_or(CORNELL_PATHS, |paths| {
        paths.parse().expect("GG_CORNELL_PATHS is a count")
    });
    assert!(
        paths > 0 && paths.is_multiple_of(CORNELL_BATCHES),
        "GG_CORNELL_PATHS is a multiple of {CORNELL_BATCHES}"
    );
    let scene = CornellBox::read(text);
    let [width, height] = scene.size;
    let Some(mut renderer) = tracing_renderer(width, height) else {
        return;
    };
    if renderer.gpu_name().contains("llvmpipe") {
        harness::skip(format!("{name} takes about a minute on lavapipe"));
        return;
    }
    renderer.read_light(true);
    // Rough glass refracts as Cycles evaluates it, which its next-event estimation takes from
    // microfacets the textbook BTDF rejects: up to 84 of the errors in an 8-pixel square of the
    // rough box's amber sphere. `rough_glass_vanishes_in_a_uniform_sky` holds the textbook BTDF.
    renderer.trace_glass_as_cycles(true);
    // Only the coated boxes have a coat over anything that Cycles layers another way.
    if name.starts_with("cornell_box_coat") && std::env::var_os("GG_CORNELL_OWN_LAYERS").is_none() {
        (renderer.trace_layers_as_cycles(Some(cycles_layers()))).expect("Cycles' layers");
    }
    // Cycles' spheres light what's inside them, as the engine's don't.
    // `a_lamp_gives_its_intensity_whatever_its_bulb` holds that.
    renderer.trace_lights_as_cycles(true);
    let mut stores = Stores {
        lights: scene.lights.clone(),
        ..Stores::default()
    };
    stores.sky = (scene.sky.as_ref()).map(|sky| sky.image(&mut stores.textures));
    let draws = scene.draws(&mut stores, |_, finish| finish.material());
    let viewpoint = scene.viewpoint();
    let viewport = filling(scene.size);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Cycles rendered `cornell_box_smooth` with `use_bump_map_correction = False`, darkening the
    // 1 to 3 px outer silhouette rim of coarse smooth spheres where interpolated/mapped normals
    // dip past `N·V <= 0`. `adapt_normal` keeps those silhouettes physically lit, so leave out
    // only the coarse spheres' 3-pixel outer silhouettes from Cycles' pixel check while verifying
    // they stay finite and at least as bright as Cycles' dimmed rim.
    let sphere_rim: Option<Vec<bool>> = (name == "cornell_box_smooth").then(|| {
        let quad_count = scene.quads.len();
        let parts = scene.parts_drawn(&mut stores, |part, _| Material {
            base_color: Vec4::new((part + 1) as f32 / 64.0, 0.0, 0.0, 1.0),
            unlit: true,
            double_sided: true,
            ..Material::default()
        });
        settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            ..stores.data(viewport, viewpoint, &parts)
        };
        render_without_ui(&mut renderer, data);
        let part_of: Vec<usize> = light_read(&renderer)
            .into_iter()
            .map(|p| (p.x * 64.0).round() as usize)
            .collect();
        let mut rim = vec![false; (width * height) as usize];
        for y in 0..height {
            for x in 0..width {
                let i = (y * width + x) as usize;
                let part = part_of[i];
                let radius = if part > quad_count { 3i32 } else { 1i32 };
                'near: for dy in -radius..=radius {
                    for dx in -radius..=radius {
                        let nx = (x as i32 + dx).clamp(0, width as i32 - 1) as u32;
                        let ny = (y as i32 + dy).clamp(0, height as i32 - 1) as u32;
                        let other = part_of[(ny * width + nx) as usize];
                        if (part > quad_count && other != part)
                            || (part <= quad_count && other > quad_count)
                        {
                            rim[i] = true;
                            break 'near;
                        }
                    }
                }
            }
        }
        rim
    });
    let view = (viewport, viewpoint, &draws);
    for (bounces, reference, error) in references {
        let (size, cycles) = load_pfm(reference);
        let (_, cycles_error) = load_pfm(error);
        assert_eq!(size, scene.size, "the reference is of the scene's size");
        let rendered = Rendered {
            name,
            size,
            mean: &cycles,
            error: &cycles_error,
        };
        compared_with_cycles(
            &mut renderer,
            &mut stores,
            view,
            paths,
            bounces,
            rendered,
            sphere_rim.as_deref(),
        );
    }
}

/// The raster's lights light two Cornell boxes as Cycles' do, pixel by pixel.
///
/// Only three point lights and the sun light each box:
///
/// - `references/cornell_box_gold.txt`: Lambertian walls, and blocks of rough gold at roughness
///   0.25, 0.5, 0.75 and 1.
/// - `references/cornell_box_bumps.txt`: normal maps on glossy gold and black plastic seen near
///   grazing, where they turn normals from the view, on a wall the sun lights from behind, and on a
///   smooth sphere.
///
/// The raster draws each as a view without an environment draws: unantialiased, untonemapped, and
/// with no light casting shadows. Its light is read back as floats. Cycles rendered each from the
/// same camera, by `tools/blender/cycles_reference.py`: direct light only, no object casting
/// shadows, and a sample at each pixel's middle, as the raster takes one. So each pixel shows the
/// same point in both, lit by the same lights, and only the BRDFs and the lights' units and falloff
/// can differ. Cycles took 16 batches of 16,384 paths a pixel: their mean, as
/// `cornell_box_gold_direct.pfm`, and its standard error, as `cornell_box_gold_direct_error.pfm`.
///
/// - Pixels beside an edge between quads, a sphere's outline, or an edge between a map's texels are
///   left out. Cycles takes about one sample in 1,000 up to half a pixel from the middle, whatever
///   its filter, so it shows 0.05% to 0.1% of the light across an edge 0.15 to 0.25 pixels away,
///   far past its noise.
/// - The raster's light is held as half floats, which some GPUs round toward zero, as an M5 Max
///   does: 0.035% dark on average. A color between two half floats, drawn unlit, shows which way
///   this GPU rounds, and each light is taken at the middle of the floats its half float stands
///   for.
/// - The raster's packed corners and normals, and its rasterizer's snapped corners, move its light
///   by up to [`RASTER_PRECISION`] of it.
///
/// Each held pixel's difference from Cycles' is held as [`held_to_cycles`] says, over Cycles'
/// standard error, that rounding and that precision. The test writes the raster's light and those
/// differences in a folder of `target/tmp` named for each box. It prints each material's light
/// against Cycles'.
pub(crate) fn the_rasters_lights_match_cycles_in_the_cornell_box() {
    let boxes: [(&str, &str, &str, &str); 2] = [
        (
            "cornell_box_gold",
            include_str!("../references/cornell_box_gold.txt"),
            "cornell_box_gold_direct.pfm",
            "cornell_box_gold_direct_error.pfm",
        ),
        (
            "cornell_box_bumps",
            include_str!("../references/cornell_box_bumps.txt"),
            "cornell_box_bumps_direct.pfm",
            "cornell_box_bumps_direct_error.pfm",
        ),
    ];
    for (name, file, mean, error) in boxes {
        rasters_light_held_to_cycles(name, &CornellBox::read(file), mean, error);
    }
}

/// [`the_rasters_lights_match_cycles_in_the_cornell_box`] in one box, `scene`, named `name`,
/// against Cycles' render of it: the filenames of its mean and its standard error under
/// `tests/references`.
fn rasters_light_held_to_cycles(name: &str, scene: &CornellBox, mean: &str, error: &str) {
    let [width, height] = scene.size;
    let mut renderer = renderer(width, height);
    renderer.read_light(true);
    let mut stores = Stores {
        lights: scene.lights.clone(),
        ..Stores::default()
    };
    let draws = scene.draws(&mut stores, |_, finish| finish.material());
    let unlit = |color: Vec4| Material {
        base_color: color,
        unlit: true,
        double_sided: true,
        ..Material::default()
    };
    // Each quad and sphere unlit: red its index plus 1 over 64 and blue its material's over 16,
    // which half floats hold exactly, and green `PROBE`, which they don't: three quarters of the
    // way from 0.75 to the next half float, 0.75 + 1/2048.
    const PROBE: f32 = 0.75 + 0.75 / 2048.0;
    let parts = scene.parts_drawn(&mut stores, |part, material| {
        unlit(Vec4::new(
            (part + 1) as f32 / 64.0,
            PROBE,
            (material + 1) as f32 / 16.0,
            1.0,
        ))
    });
    // And unlit again for each place in the materials' lists of maps: red each texel's number
    // there ([`BoxTexture::numbered`]), black where a material has no map in that place.
    let numbered: Vec<(&str, Sampled)> = (scene.textures.iter())
        .map(|(name, texture)| (name.as_str(), texture.numbered(&mut stores, name)))
        .collect();
    let maps_of = |material: usize| {
        let name = &scene.materials[material].0;
        (scene.maps.iter()).filter(move |map| map.material == *name)
    };
    let most_maps = (0..scene.materials.len())
        .map(|material| maps_of(material).count())
        .max()
        .unwrap_or(0);
    let texels: Vec<Draws> = (0..most_maps)
        .map(|place| {
            scene.parts_drawn(&mut stores, |_, material| {
                let Some(map) = maps_of(material).nth(place) else {
                    return unlit(Vec4::new(0.0, 0.0, 0.0, 1.0));
                };
                let found = numbered.iter().find(|(name, _)| *name == map.texture);
                Material {
                    base_color_texture: found.expect("a map's texture").1,
                    ..unlit(Vec4::ONE)
                }
            })
        })
        .collect();
    let (viewport, viewpoint) = (filling(scene.size), scene.viewpoint());
    for drawn in [&draws, &parts].into_iter().chain(&texels) {
        settle(&mut renderer, &mut stores, viewport, viewpoint, drawn);
    }
    // Black where nothing is drawn, as Cycles' world is.
    let mut light_of = |draws: &Draws| {
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        light_read(&renderer)
    };
    let shown = light_of(&parts);
    let texel_of: Vec<Vec<u8>> = (texels.iter())
        .map(|drawn| {
            (light_of(drawn).iter())
                .map(|shown| (shown.x * 255.0).round() as u8)
                .collect()
        })
        .collect();
    let light = light_of(&draws);
    let drawn_of: Vec<u8> = (shown.iter())
        .map(|shown| (shown.x * 64.0).round() as u8)
        .collect();
    let part_of: Vec<u8> = (shown.iter())
        .map(|shown| (shown.z * 16.0).round() as u8)
        .collect();
    let probes: HashSet<u32> = (shown.iter())
        .filter(|shown| shown.y > 0.0)
        .map(|shown| shown.y.to_bits())
        .collect();
    assert_eq!(probes.len(), 1, "every pixel rounds as the others do");
    let toward_zero = shown.iter().any(|shown| shown.y == 0.75);
    let edge = |i: usize| {
        let [x, y] = [i as u32 % width, i as u32 / width];
        let alike = |dx: i32, dy: i32| {
            let [near_x, near_y] = [x as i32 + dx, y as i32 + dy];
            let inside =
                (0..width as i32).contains(&near_x) && (0..height as i32).contains(&near_y);
            if !inside {
                return true;
            }
            let near = (near_y as u32 * width + near_x as u32) as usize;
            drawn_of[near] == drawn_of[i] && texel_of.iter().all(|texel| texel[near] == texel[i])
        };
        !(-1..=1).all(|dy| (-1..=1).all(|dx| alike(dx, dy)))
    };
    let mut left_out: Vec<bool> = (0..light.len()).map(edge).collect();
    let (size, cycles) = load_pfm(mean);
    let (_, cycles_error) = load_pfm(error);
    assert_eq!(size, scene.size, "the reference is of the scene's size");
    let names: Vec<String> = (scene.materials.iter())
        .map(|(name, _)| name.clone())
        .collect();
    // Cycles rendered `cornell_box_bumps` with `use_bump_map_correction = False`, dropping grazing
    // normal-mapped surfaces (`gold`, `black`, `green` seen at 11–19° with 45° tilts) and coarse
    // silhouette bumps (`knobbly`) where `N·V <= 0`. Hold the head-on walls (`plain`, and `back`
    // which still carries the same 45° normal map head-on) to Cycles as usual, and assert that the
    // grazing surfaces stay finite, bounded, and lit where Cycles went black.
    if name == "cornell_box_bumps" {
        let mut adapted_blackout_pixels = 0usize;
        let mut adapted_blackout_sum = 0.0f64;
        for i in 0..light.len() {
            let part = part_of[i] as usize;
            let mat = part
                .checked_sub(1)
                .and_then(|idx| names.get(idx))
                .map(String::as_str);
            if matches!(mat, Some("gold" | "black" | "green" | "knobbly")) {
                let p = light[i];
                assert!(
                    p.is_finite() && p.min_element() >= 0.0 && p.max_element() < 64.0,
                    "{name}: adapted grazing pixel {i} ({mat:?}) out of physical bounds: {p:?}"
                );
                if !left_out[i]
                    && matches!(mat, Some("gold" | "black"))
                    && luminance(cycles[i]) < 1e-4
                {
                    adapted_blackout_pixels += 1;
                    adapted_blackout_sum += f64::from(luminance(p));
                }
                left_out[i] = true;
            }
        }
        assert!(
            adapted_blackout_pixels > 100
                && adapted_blackout_sum / adapted_blackout_pixels as f64 > 0.005,
            "{name}: expected grazing gold/black bumps to stay lit where Cycles went black \
             (pixels={adapted_blackout_pixels}, mean={})",
            adapted_blackout_sum / adapted_blackout_pixels.max(1) as f64
        );
    }
    let by = if CUT_MESHLETS.load(Ordering::Relaxed) {
        "_by_meshlets"
    } else {
        ""
    };
    let engine = Engine {
        what: format!(
            "the raster{}, its halves rounded {}",
            by.replace('_', " "),
            if toward_zero {
                "toward zero"
            } else {
                "to the nearest"
            }
        ),
        light: &light,
        variance: &vec![DVec3::ZERO; light.len()],
        toward_zero: Some(toward_zero),
        precision: RASTER_PRECISION,
        left_out: Some(&left_out),
        light_file: format!("raster{by}"),
        z_file: format!("z{by}"),
        parts: Some(Parts {
            of: &part_of,
            names: &names,
        }),
    };
    let rendered = Rendered {
        name,
        size,
        mean: &cycles,
        error: &cycles_error,
    };
    held_to_cycles(&engine, &rendered);
    shut_down(renderer);
}

/// The share of its light the raster's own precision may move it by, past its rounding to half
/// floats: its packed corners and normals, and its rasterizer's snapped corners. In
/// [`the_rasters_lights_match_cycles_in_the_cornell_box`], its two ways of finding a pixel's point,
/// forward and by meshlets, differ by up to 0.026% over a square of 8 pixels.
const RASTER_PRECISION: f64 = 2e-4;

/// A Cornell box's reference: the most a path bounces, then the filenames of Cycles' mean and its
/// standard error under `tests/references`.
type CyclesRender = (u32, &'static str, &'static str);

/// Cycles' render of a Cornell box at some bounces: the box's name, which names the folder the
/// test writes in, the render's size, and each pixel's mean and its standard error, top row first.
struct Rendered<'a> {
    name: &'a str,
    size: [u32; 2],
    mean: &'a [Vec3],
    error: &'a [Vec3],
}

/// Checks the light `view` shows, traced `paths` a pixel bouncing at most `bounces` times, against
/// Cycles' render of it, as [`paths_traced_through_the_cornell_box_match_cycles`] says.
fn compared_with_cycles(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    paths: u32,
    bounces: u32,
    rendered: Rendered,
    left_out: Option<&[bool]>,
) {
    let pixels = (rendered.size[0] * rendered.size[1]) as usize;
    // Each pixel's mean so far, and the sum of its batches' squared means.
    let mut mean = vec![Vec3::ZERO; pixels];
    let mut squares = vec![DVec3::ZERO; pixels];
    for batch in 1..=CORNELL_BATCHES {
        let read = traced_light(
            renderer,
            stores,
            view,
            batch * (paths / CORNELL_BATCHES),
            bounces,
        );
        for ((now, before), squares) in read.iter().zip(&mut mean).zip(&mut squares) {
            let batch_mean = *now * batch as f32 - *before * (batch - 1) as f32;
            *squares += (batch_mean * batch_mean).as_dvec3();
            *before = *now;
        }
    }
    // The variance of each pixel's mean: its batches' spread, or at least what Cycles' spread says a
    // path of its varies by.
    let batches = f64::from(CORNELL_BATCHES);
    let variance: Vec<DVec3> = (mean.iter().zip(&squares).zip(rendered.error))
        .map(|((mean, squares), cycles_error)| {
            let mean = mean.as_dvec3();
            let spread = (*squares - batches * mean * mean) / (batches - 1.0);
            let error = cycles_error.as_dvec3();
            (spread.max(DVec3::ZERO) / batches).max(error * error * CYCLES_PATHS / f64::from(paths))
        })
        .collect();
    if let Some(masked) = left_out {
        for (i, &is_rim) in masked.iter().enumerate() {
            if !is_rim {
                continue;
            }
            let p = mean[i];
            assert!(
                p.is_finite() && p.min_element() >= 0.0,
                "{}: sphere silhouette pixel {i} is non-finite or negative: {p:?}",
                rendered.name
            );
            for c in 0..3 {
                let err = (variance[i][c]
                    + f64::from(rendered.error[i][c]) * f64::from(rendered.error[i][c]))
                .sqrt();
                assert!(
                    f64::from(p[c]) + 6.0 * err + 1e-3 >= f64::from(rendered.mean[i][c]),
                    "{}: sphere silhouette pixel {i} ch {c} darkened below Cycles ({} vs {})",
                    rendered.name,
                    p[c],
                    rendered.mean[i][c]
                );
            }
        }
    }
    let walked = if WALKED.load(Ordering::Relaxed) {
        "_walked"
    } else {
        ""
    };
    let engine = Engine {
        what: format!(
            "{paths} paths a pixel bouncing up to {bounces} times{}",
            walked.replace('_', " ")
        ),
        light: &mean,
        variance: &variance,
        toward_zero: None,
        precision: 0.0,
        left_out,
        light_file: format!("traced_{bounces}{walked}"),
        z_file: format!("z_{bounces}{walked}"),
        parts: None,
    };
    held_to_cycles(&engine, &rendered);
}

/// The light an engine rendered of a Cornell box, which [`held_to_cycles`] holds to Cycles'.
struct Engine<'a> {
    /// What rendered it, for the summary.
    what: String,
    /// Each pixel's light, top row first, and its mean's variance: 0 where nothing varies.
    light: &'a [Vec3],
    variance: &'a [DVec3],
    /// Whether the GPU rounded the light toward zero as it stored it in half floats, else to the
    /// nearest. Where that's unknown, the rounding counts as a part in 1,000 either way.
    toward_zero: Option<bool>,
    /// The share of its light the engine's own precision may move it by, past its rounding: 0 for
    /// an engine whose noise hides it.
    precision: f64,
    /// The pixels left out, each true: none where `None`.
    left_out: Option<&'a [bool]>,
    /// The names of the images the light and each pixel's difference over the errors are written
    /// as, without their extensions.
    light_file: String,
    z_file: String,
    /// What each pixel shows, for a summary of each part's light.
    parts: Option<Parts<'a>>,
}

/// What each pixel of a box shows: a part's index plus 1, 0 for none, and each part's name.
struct Parts<'a> {
    of: &'a [u8],
    names: &'a [String],
}

/// Checks `engine`'s light against Cycles' `rendered`, as
/// [`paths_traced_through_the_cornell_box_match_cycles`] says.
///
/// - A pixel's error is the larger of its own and its 3 by 3 neighbors' mean.
/// - Each mean's difference from Cycles', over both standard errors and the rounding of the
///   engine's to a half float, lies within 6 at every pixel, within 5 for each square of 8 pixels a
///   side, and within 4 for the image, over the pixels not left out.
/// - Where the GPU's rounding is known, it's uniform over a half float's step at a pixel. Over a
///   square and the image it counts in full, with the engine's `precision`, past the errors:
///   neighbors on a smooth surface round alike.
///
/// Writes the light and each pixel's difference over the errors in the box's folder, as PFMs and
/// PNGs, and prints where, with each part's light against Cycles' where `engine` has parts.
fn held_to_cycles(engine: &Engine, rendered: &Rendered) {
    let Rendered {
        name,
        size,
        mean: cycles,
        error: cycles_error,
    } = *rendered;
    let [width, height] = size;
    let pixels = (width * height) as usize;
    let held = |i: usize| engine.left_out.is_none_or(|left_out| !left_out[i]);
    // Each light as the middle of the floats its half float stands for, and its rounding's
    // variance: uniform over a half float's step where the GPU's rounding is known, else a part in
    // 2^11 taken as a part in 1,000.
    let step = |half: f32| {
        let exponent = math::libm::floorf(math::libm::log2f(half.max(f32::MIN_POSITIVE)));
        math::libm::exp2f(exponent.max(-14.0) - 10.0)
    };
    let mean: Vec<Vec3> = (engine.light.iter())
        .map(|light| match engine.toward_zero {
            Some(true) => *light + Vec3::from_array(light.to_array().map(step)) * 0.5,
            _ => *light,
        })
        .collect();
    let rounding = |i: usize, channel: usize| match engine.toward_zero {
        Some(_) => {
            let step = f64::from(step(engine.light[i][channel]));
            step * step / 12.0
        }
        None => {
            let part = 1e-3 * f64::from(mean[i][channel].max(cycles[i][channel])) + 1e-6;
            part * part
        }
    };
    let precision = |i: usize, channel: usize| {
        engine.precision * f64::from(mean[i][channel].max(cycles[i][channel]))
    };
    // What a square's and the image's differences may hold past their errors, in full: each
    // pixel's rounding and precision, where its rounding is known.
    let allowed = |i: usize, channel: usize| match engine.toward_zero {
        Some(_) => 0.5 * f64::from(step(engine.light[i][channel])) + precision(i, channel),
        None => 0.0,
    };
    // What a pixel's own difference is held to: the larger of that and its 3 by 3 neighbors' mean.
    let pooled: Vec<DVec3> = (0..pixels)
        .map(|i| {
            let [x, y] = [i as u32 % width, i as u32 / width];
            let (mut sum, mut count) = (DVec3::ZERO, 0.0);
            for near_y in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for near_x in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    sum += engine.variance[(near_y * width + near_x) as usize];
                    count += 1.0;
                }
            }
            engine.variance[i].max(sum / count)
        })
        .collect();
    // Each mean's variance about Cycles', of the engine's `variances`: both standard errors
    // squared, then at a pixel the rounding and precision, and over squares and the image the
    // rounding where it's unknown.
    let errors = |variances: &[DVec3], i: usize, channel: usize| {
        let reference = f64::from(cycles_error[i][channel]) * f64::from(cycles_error[i][channel]);
        variances[i][channel] + reference
    };
    let variance = |variances: &[DVec3], i: usize, channel: usize| {
        let precision = precision(i, channel);
        errors(variances, i, channel) + rounding(i, channel) + precision * precision
    };
    let spread = |i: usize, channel: usize| match engine.toward_zero {
        Some(_) => errors(engine.variance, i, channel),
        None => errors(engine.variance, i, channel) + rounding(i, channel),
    };
    // How far differences summing to `differs` stray, past `allowed` of them, over errors of
    // variance `varies`.
    let strays = |differs: f64, allowed: f64, varies: f64| {
        let past = (differs.abs() - allowed).max(0.0);
        if past > 0.0 {
            past.copysign(differs) / varies.sqrt()
        } else {
            0.0
        }
    };
    let difference =
        |i: usize, channel: usize| f64::from(mean[i][channel]) - f64::from(cycles[i][channel]);
    let mut z = vec![DVec3::ZERO; pixels];
    let mut worst = (0.0, 0, 0);
    for (i, z) in z.iter_mut().enumerate().filter(|(i, _)| held(*i)) {
        for channel in 0..3 {
            z[channel] = difference(i, channel) / variance(&pooled, i, channel).sqrt();
            if z[channel].abs() > f64::abs(worst.0) {
                worst = (z[channel], i, channel);
            }
        }
    }
    // How far the pixels' differences over their errors spread: about 1 where the errors are
    // right.
    let held_count = (0..pixels).filter(|i| held(*i)).count();
    let count = 3.0 * held_count as f64;
    let mean_z = z.iter().map(|z| z.element_sum()).sum::<f64>() / count;
    let spread_z =
        (z.iter().map(|z| z.length_squared()).sum::<f64>() / count - mean_z * mean_z).sqrt();
    let image_z: [f64; 3] = std::array::from_fn(|channel| {
        let held_pixels = || (0..pixels).filter(|i| held(*i));
        let differs: f64 = held_pixels().map(|i| difference(i, channel)).sum();
        let allows: f64 = held_pixels().map(|i| allowed(i, channel)).sum();
        let varies: f64 = held_pixels().map(|i| spread(i, channel)).sum();
        strays(differs, allows, varies)
    });
    const SQUARE: u32 = 8;
    let mut worst_square = (0.0, [0, 0], 0);
    for top in (0..height).step_by(SQUARE as usize) {
        for left in (0..width).step_by(SQUARE as usize) {
            for channel in 0..3 {
                let (mut differs, mut allows, mut varies) = (0.0, 0.0, 0.0);
                for y in top..(top + SQUARE).min(height) {
                    for x in left..(left + SQUARE).min(width) {
                        let i = (y * width + x) as usize;
                        if held(i) {
                            differs += difference(i, channel);
                            allows += allowed(i, channel);
                            varies += spread(i, channel);
                        }
                    }
                }
                let z = strays(differs, allows, varies);
                if z.abs() > f64::abs(worst_square.0) {
                    worst_square = (z, [left, top], channel);
                }
            }
        }
    }
    let image_mean = |light: &[Vec3]| light.iter().copied().sum::<Vec3>() / pixels as f32;
    let (engine_mean, cycles_mean) = (image_mean(&mean), image_mean(cycles));
    let walked = if WALKED.load(Ordering::Relaxed) {
        "_walked"
    } else {
        ""
    };
    let out = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}{walked}-{}", std::process::id()));
    fs::create_dir_all(&out).expect("a folder for the test's images");
    let z_light: Vec<Vec3> = z.iter().map(|z| z.as_vec3()).collect();
    write_pfm(&out.join(format!("{}.pfm", engine.light_file)), size, &mean);
    write_pfm(&out.join(format!("{}.pfm", engine.z_file)), size, &z_light);
    let light_png: Vec<u8> = (mean.iter())
        .flat_map(|light| {
            let [r, g, b] = light.to_array().map(encoded);
            [r, g, b, 255]
        })
        .collect();
    let light_png_path = out.join(format!("{}.png", engine.light_file));
    write_png(&light_png_path, width, height, &light_png);
    let z_png: Vec<u8> = (z.iter())
        .flat_map(|z| {
            let z = z.element_sum() / 3.0;
            let over = ((z / 6.0).clamp(0.0, 1.0) * 255.0) as u8;
            let under = ((-z / 6.0).clamp(0.0, 1.0) * 255.0) as u8;
            [over, 0, under, 255]
        })
        .collect();
    let z_png_path = out.join(format!("{}.png", engine.z_file));
    write_png(&z_png_path, width, height, &z_png);
    if let Some(parts) = &engine.parts {
        for (part, part_name) in (1..).zip(parts.names) {
            let (mut engine_sum, mut cycles_sum, mut shown, mut farthest) = (0.0, 0.0, 0, 0.0);
            for i in (0..pixels).filter(|i| held(*i) && parts.of[*i] == part) {
                engine_sum += f64::from(luminance(mean[i]));
                cycles_sum += f64::from(luminance(cycles[i]));
                shown += 1;
                farthest = (z[i].to_array().into_iter()).fold(farthest, |far: f64, z| {
                    if z.abs() > far.abs() { z } else { far }
                });
            }
            let off = if cycles_sum > 0.0 {
                format!(
                    "{:+.2}% of Cycles' light",
                    100.0 * (engine_sum / cycles_sum - 1.0)
                )
            } else {
                format!("{engine_sum} where Cycles shows no light")
            };
            println!(
                "{name}: {part_name}: {off} over its {shown} pixels held; its farthest pixel's \
                 difference over the errors {farthest:.2}"
            );
        }
    }
    let (z, i, channel) = worst;
    let (square_z, square, square_channel) = worst_square;
    let summary = format!(
        "{}, {held_count} pixels held: the image's mean {engine_mean} against Cycles' \
         {cycles_mean}, {image_z:.2?} over its errors; the pixels' differences over theirs spread \
         {spread_z:.3}, the farthest pixel's {z:.2} at {:?} in channel {channel}, the farthest \
         square's {square_z:.2} at {square:?} in channel {square_channel}; images in {}",
        engine.what,
        [i as u32 % width, i as u32 / width],
        out.display()
    );
    println!("{name}: {summary}");
    assert!(z.abs() < 6.0, "a pixel strays too far: {summary}");
    assert!(square_z.abs() < 5.0, "a square strays too far: {summary}");
    let image_z = image_z
        .into_iter()
        .fold(0.0, |far: f64, z| far.max(z.abs()));
    assert!(image_z < 4.0, "the image strays too far: {summary}");
}

/// A scene file of the Cornell box's format, as `references/cornell_box.txt` says, with the lights
/// `references/cornell_box_lights.txt` adds, the metals `references/cornell_box_metal.txt` adds,
/// the plastics `references/cornell_box_plastic.txt` adds, the textures
/// `references/cornell_box_textured.txt` adds, the spheres `references/cornell_box_smooth.txt`
/// adds, the glass `references/cornell_box_glass.txt` adds and the sky `references/open_sky.txt`
/// adds.
struct CornellBox {
    size: [u32; 2],
    /// Where the camera is, a point it looks at, and its field of view from top to bottom, in
    /// degrees.
    camera: (Vec3, Vec3, f32),
    /// Each material's name and what it is.
    materials: Vec<(String, Finish)>,
    /// Each texture's name and texels.
    textures: Vec<(String, BoxTexture)>,
    /// Each material's maps.
    maps: Vec<BoxMap>,
    /// Each quad's material, corners and texture coordinates: 0 where its line gives none.
    quads: Vec<(String, [Vec3; 4], [Vec2; 4])>,
    spheres: Vec<BoxSphere>,
    /// Its point lights and suns, at an exposure of 1.
    lights: Vec<RenderLight>,
    sky: Option<BoxSky>,
}

/// A texture of a [`CornellBox`], sampled at the nearest texel.
struct BoxTexture {
    size: [u32; 2],
    /// A normal map's, else sRGB colors if `srgb`, else bytes read as stored.
    normal: bool,
    srgb: bool,
    wrap: Wrap,
    /// Its texels as its lines give them, its top row first: R, G and B, each 0 to 255, or a unit
    /// normal's X and Y.
    texels: Vec<f32>,
}

impl BoxTexture {
    /// Itself added to `stores` as `name`, sampled at the nearest texel.
    ///
    /// Colors are 8-bit sRGB with levels averaged, which only emitters' estimates of their power
    /// read, and bytes a metallic-roughness map's. A normal map is half floats of its X, Y and Z
    /// each as (N + 1) / 2, its Z what X and Y leave of a unit's length.
    fn sampled(&self, stores: &mut Stores, name: &str) -> Sampled {
        let [width, height] = self.size;
        let count = (width * height) as usize;
        let added = if self.normal {
            assert_eq!(self.texels.len(), 2 * count, "{name}: X and Y a texel");
            let pixels: Vec<u8> = (self.texels.as_chunks::<2>().0.iter())
                .flat_map(|&[x, y]| {
                    let z = (1.0 - x * x - y * y).max(0.0).sqrt();
                    let halves = [x, y, z, 1.0].map(|n| math::to_half((n + 1.0) / 2.0));
                    halves.into_iter().flat_map(u16::to_le_bytes)
                })
                .collect();
            stores.textures.add(name, self.size, pixels, Texels::Hdr)
        } else {
            assert_eq!(self.texels.len(), 3 * count, "{name}: R, G and B a texel");
            let pixels: Vec<u8> = (self.texels.as_chunks::<3>().0.iter())
                .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255.0].map(|byte| byte as u8))
                .collect();
            let texels = if self.srgb {
                Texels::from(Mipmaps::Averaged)
            } else {
                Texels::Map(Map::MetallicRoughness)
            };
            stores.textures.add(name, self.size, pixels, texels)
        };
        Sampled {
            texture: added.expect("a texture"),
            nearest: true,
            wrap: self.wrap,
        }
    }

    /// A texture of its size, added to `stores` as `name` numbered, sampled as it is: each texel's
    /// red its index plus 1, top row first, over 255.
    fn numbered(&self, stores: &mut Stores, name: &str) -> Sampled {
        let [width, height] = self.size;
        let count = width * height;
        assert!(
            count < 255,
            "{name}: under 255 texels, so a byte numbers each"
        );
        let pixels: Vec<u8> = (0..count).flat_map(|i| [i as u8 + 1, 0, 0, 255]).collect();
        let added =
            (stores.textures).add(&format!("{name} numbered"), self.size, pixels, Texels::Data);
        Sampled {
            texture: added.expect("a texture"),
            nearest: true,
            wrap: self.wrap,
        }
    }
}

/// A material's map of a [`CornellBox`]: the material, the slot it fills, the texture's name, and
/// for a normal map, how much it scales X and Y.
struct BoxMap {
    material: String,
    slot: Slot,
    texture: String,
    scale: f32,
}

/// What a [`BoxMap`] maps: glTF's base color (or reflectance), metallic-roughness, normal or
/// emissive map.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Color,
    Surface,
    Normal,
    Emission,
}

/// The sky of a [`CornellBox`], laid out as `references/open_sky.txt` says.
struct BoxSky {
    /// Its image's texels across and down.
    size: [u32; 2],
    /// Its radiance at the zenith, at the horizon and below it, then its glow's toward the sun.
    zenith: DVec3,
    horizon: DVec3,
    ground: DVec3,
    glow: DVec3,
    /// The way toward its sun in its image, of any length, and the sun's radiance.
    toward_sun: DVec3,
    sun: DVec3,
    /// The sun's radius, and how far the image is turned about +Y, in degrees.
    radius: f64,
    turn: f64,
}

impl BoxSky {
    /// Its image added to `textures` as the sky, turned, each texel as its file's format says.
    ///
    /// Each texel is worked out in the order of operations `tools/blender/cycles_reference.py`
    /// takes, so both hold the same half floats.
    fn image(&self, textures: &mut Textures) -> SkyImage {
        use std::f64::consts::PI;
        let (sin, cos) = (math::libm::sin, math::libm::cos);
        let [width, height] = self.size;
        let length = (self.toward_sun.x * self.toward_sun.x
            + self.toward_sun.y * self.toward_sun.y
            + self.toward_sun.z * self.toward_sun.z)
            .sqrt();
        let toward = self.toward_sun / length;
        // Degrees to radians by Python's `math.radians`, as numpy's does it.
        let radians = PI / 180.0;
        let reach = cos(self.radius * radians);
        let texture = sky_texture(textures, self.size, |x, y| {
            let across = 2.0 * PI * ((f64::from(x) + 0.5) / f64::from(width) - 0.5);
            let down = PI * (f64::from(y) + 0.5) / f64::from(height);
            let sine = sin(down);
            let way = DVec3::new(sine * cos(across), cos(down), sine * sin(across));
            let facing = way.x * toward.x + way.y * toward.y + way.z * toward.z;
            let mut light = if way.y >= 0.0 {
                self.horizon + (self.zenith - self.horizon) * way.y
            } else {
                self.ground
            };
            let squared = facing.max(0.0) * facing.max(0.0);
            let fourth = squared * squared;
            light += self.glow * (fourth * fourth);
            if facing >= reach {
                light += self.sun;
            }
            light.as_vec3().to_array()
        });
        SkyImage {
            texture,
            luminance: 1.0,
            rotation: (self.turn * radians) as f32,
        }
    }
}

/// A smooth sphere of a [`CornellBox`], laid out as `references/cornell_box_smooth.txt` says.
struct BoxSphere {
    material: String,
    center: Vec3,
    radius: f32,
    /// Its columns about +Y and its rows down it.
    segments: u32,
    rings: u32,
    /// How many times its texture coordinates run about it and down it.
    repeats: Vec2,
}

impl BoxSphere {
    /// Its triangles' corners, three a triangle, their normals out from its middle and their
    /// tangents MikkTSpace's. Its layout lets those be known without running MikkTSpace, as its
    /// file's format says: along the circle of latitude, or on the seam and at the poles, along
    /// the one column's edge. Every bitangent runs up the texture, so each W is 1.
    fn vertices(&self) -> Vec<ModelVertex> {
        use std::f64::consts::{PI, TAU};
        let [segments, rings] = [self.segments, self.rings];
        // The way out to corner (i, j), from +Y down and from +Z toward +X; the poles exactly.
        let out = |i: u32, j: u32| -> DVec3 {
            if j == 0 || j == rings {
                return if j == 0 { DVec3::Y } else { DVec3::NEG_Y };
            }
            let theta = PI * f64::from(j) / f64::from(rings);
            let phi = TAU * f64::from(i) / f64::from(segments);
            let (sin, cos) = (math::libm::sin, math::libm::cos);
            DVec3::new(sin(theta) * sin(phi), cos(theta), sin(theta) * cos(phi))
        };
        // Column i's edge along the circle of ring j, U rising, squared to `normal`.
        let along = |i: u32, j: u32, normal: DVec3| {
            let edge = out(i + 1, j) - out(i, j);
            (edge - normal * normal.dot(edge)).normalize()
        };
        let vertex = |normal: DVec3, tangent: DVec3, uv: Vec2| ModelVertex {
            position: self.center + self.radius * normal.as_vec3(),
            uv,
            color: Vec4::ONE,
            normal: normal.as_vec3(),
            tangent: tangent.as_vec3().extend(1.0),
        };
        let uv = |i: f32, j: f32| self.repeats * Vec2::new(i / segments as f32, j / rings as f32);
        let at = |i: u32, j: u32| {
            let normal = out(i, j);
            let tangent = if i == 0 {
                along(0, j, normal)
            } else if i == segments {
                along(segments - 1, j, normal)
            } else {
                let phi = TAU * f64::from(i) / f64::from(segments);
                DVec3::new(math::libm::cos(phi), 0.0, -math::libm::sin(phi))
            };
            vertex(normal, tangent, uv(i as f32, j as f32))
        };
        let mut corners = Vec::new();
        for i in 0..segments {
            // The poles' corners, each its column's own.
            let middle = i as f32 + 0.5;
            let top = vertex(DVec3::Y, along(i, 1, DVec3::Y), uv(middle, 0.0));
            let bottom = vertex(
                DVec3::NEG_Y,
                along(i, rings - 1, DVec3::NEG_Y),
                uv(middle, rings as f32),
            );
            corners.extend([top, at(i, 1), at(i + 1, 1)]);
            corners.extend([bottom, at(i + 1, rings - 1), at(i, rings - 1)]);
            for j in 1..rings - 1 {
                let [a, b, c, d] = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
                if (i + j) % 2 == 0 {
                    corners.extend([a, d, c, a, c, b]);
                } else {
                    corners.extend([a, d, b, b, d, c]);
                }
            }
        }
        corners
    }
}

/// The vertices of `quads`, each corners and their texture coordinates, two flat triangles a quad
/// whose corners are their own: of its first, second and third corners, and of its first, third
/// and fourth. Each triangle's tangent is [`tangent_of`] it.
pub(crate) fn flat<'a>(
    quads: impl Iterator<Item = (&'a [Vec3; 4], &'a [Vec2; 4])>,
) -> Vec<ModelVertex> {
    let mut vertices = Vec::new();
    for (corners, uvs) in quads {
        for triangle in [[0, 1, 2], [0, 2, 3]] {
            let [a, b, c] = triangle.map(|at| corners[at]);
            let normal = (b - a).cross(c - a).normalize();
            let tangent = tangent_of([a, b, c], triangle.map(|at| uvs[at]), normal);
            vertices.extend(triangle.map(|at| ModelVertex {
                position: corners[at],
                uv: uvs[at],
                color: Vec4::ONE,
                normal,
                tangent,
            }));
        }
    }
    vertices
}

/// The tangent of a flat triangle of `corners` and texture coordinates `uvs`, facing `normal`, as
/// MikkTSpace gives Cycles a flat triangle's: along U, square to the normal, its W the sign that
/// runs the bitangent, `cross(normal, tangent) * W`, up the texture, as Blender's V runs. Any
/// tangent square to the normal where the coordinates span no area.
fn tangent_of(corners: [Vec3; 3], uvs: [Vec2; 3], normal: Vec3) -> Vec4 {
    let [along_first, along_second] = [corners[1] - corners[0], corners[2] - corners[0]];
    let [first, second] = [uvs[1] - uvs[0], uvs[2] - uvs[0]];
    let area = first.perp_dot(second);
    if area == 0.0 {
        return normal.any_orthonormal_vector().extend(1.0);
    }
    // The triangle's change of place with U and with V, glTF's, down the texture.
    let by_u = (along_first * second.y - along_second * first.y) / area;
    let by_v = (along_second * first.x - along_first * second.x) / area;
    let tangent = (by_u - normal * normal.dot(by_u)).normalize();
    let sign = if normal.cross(tangent).dot(by_v) > 0.0 {
        -1.0
    } else {
        1.0
    };
    tangent.extend(sign)
}

/// Draws `vertices`, three a triangle, a mesh named `name` added to `stores`, in `material`, into
/// `draws`.
pub(crate) fn draw_triangles(
    stores: &mut Stores,
    draws: &mut Draws,
    name: &str,
    vertices: &[ModelVertex],
    material: &Material,
) {
    let indices: Vec<u32> = (0..vertices.len() as u32).collect();
    let mesh = add_model(&mut stores.meshes, name, vertices, &indices);
    let material = stores.materials.add(material);
    let draw = MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders);
    draws.push_draw(Mat4::IDENTITY, &draw, 0);
}

/// A material of a [`CornellBox`].
#[derive(Clone, Copy)]
pub(crate) enum Finish {
    /// Lambertian: its reflectance, and the radiance it gives off.
    Matte { reflectance: Vec3, emission: Vec3 },
    /// glTF's metal: its color head-on and its roughness.
    Metal { color: Vec3, roughness: f32 },
    /// glTF's dielectric, of specular factor 1: its base color and its roughness.
    Plastic { color: Vec3, roughness: f32 },
    /// glTF's metallic-roughness material whole: its base color, metallic and roughness, its IOR,
    /// specular factor and color, and its clearcoat's factor and roughness.
    Layered {
        color: Vec3,
        metal: f32,
        roughness: f32,
        ior: f32,
        specular: f32,
        specular_color: Vec3,
        clearcoat: [f32; 2],
    },
    /// A solid's glass, glTF's transmission of 1 in a volume: its base color, roughness and IOR,
    /// and the attenuation color it takes on each distance, if it absorbs.
    Glass {
        color: Vec3,
        roughness: f32,
        ior: f32,
        absorbs: Option<(Vec3, f32)>,
    },
    /// A thin wall's glass, glTF's transmission of 1 without a volume: its base color, roughness
    /// and IOR.
    Pane {
        color: Vec3,
        roughness: f32,
        ior: f32,
    },
}

impl Finish {
    /// The engine's material of it, double-sided: a dielectric of specular factor 0 for Lambertian.
    pub(crate) fn material(self) -> Material {
        match self {
            Self::Matte {
                reflectance,
                emission,
            } => Material {
                base_color: reflectance.extend(1.0),
                workflow: metallic(0.0, 1.0),
                specular: 0.0,
                emissive: emission,
                double_sided: true,
                ..Material::default()
            },
            Self::Metal { color, roughness } => Material {
                base_color: color.extend(1.0),
                workflow: metallic(1.0, roughness),
                double_sided: true,
                ..Material::default()
            },
            Self::Plastic { color, roughness } => Material {
                base_color: color.extend(1.0),
                workflow: metallic(0.0, roughness),
                double_sided: true,
                ..Material::default()
            },
            Self::Layered {
                color,
                metal,
                roughness,
                ior,
                specular,
                specular_color,
                clearcoat: [factor, coat_roughness],
            } => Material {
                base_color: color.extend(1.0),
                workflow: metallic(metal, roughness),
                ior,
                specular,
                specular_color,
                clearcoat: (factor > 0.0).then(|| Clearcoat {
                    factor,
                    roughness: coat_roughness,
                    ..Clearcoat::default()
                }),
                double_sided: true,
                ..Material::default()
            },
            Self::Glass {
                color,
                roughness,
                ior,
                absorbs,
            } => {
                let (attenuation_color, attenuation_distance) =
                    absorbs.unwrap_or((Vec3::ONE, f32::INFINITY));
                Material {
                    base_color: color.extend(1.0),
                    workflow: metallic(0.0, roughness),
                    transmission: 1.0,
                    volume: Some(Volume {
                        attenuation_color,
                        attenuation_distance,
                    }),
                    ior,
                    double_sided: true,
                    ..Material::default()
                }
            }
            Self::Pane {
                color,
                roughness,
                ior,
            } => Material {
                base_color: color.extend(1.0),
                workflow: metallic(0.0, roughness),
                transmission: 1.0,
                ior,
                double_sided: true,
                ..Material::default()
            },
        }
    }
}

impl CornellBox {
    /// Its quads and spheres drawn, a mesh of each material's in `stores`: each quad's triangles
    /// flat, their corners their own, and each sphere's smooth. Each mesh draws in the material
    /// `material` makes of its material's index and finish, with the material's maps, its textures
    /// added to `stores`.
    fn draws(&self, stores: &mut Stores, material: impl Fn(usize, Finish) -> Material) -> Draws {
        let textures: Vec<(&str, Sampled)> = (self.textures.iter())
            .map(|(name, texture)| (name.as_str(), texture.sampled(stores, name)))
            .collect();
        let mut draws = Draws::default();
        for (i, (material_name, finish)) in self.materials.iter().enumerate() {
            let quads = (self.quads.iter()).filter(|(of, ..)| of == material_name);
            let mut vertices = flat(quads.map(|(_, corners, uvs)| (corners, uvs)));
            let spheres = (self.spheres.iter()).filter(|sphere| sphere.material == *material_name);
            vertices.extend(spheres.flat_map(BoxSphere::vertices));
            if vertices.is_empty() {
                continue;
            }
            let mut drawn = material(i, *finish);
            for map in (self.maps.iter()).filter(|map| map.material == *material_name) {
                let found = textures.iter().find(|(name, _)| *name == map.texture);
                let sampled = found.expect("a map's texture").1;
                match map.slot {
                    Slot::Color => drawn.base_color_texture = sampled,
                    Slot::Surface => drawn.metallic_roughness_texture = sampled,
                    Slot::Normal => {
                        drawn.normal_texture = Some(sampled);
                        drawn.normal_scale = map.scale;
                    }
                    Slot::Emission => drawn.emissive_texture = sampled,
                }
            }
            draw_triangles(stores, &mut draws, material_name, &vertices, &drawn);
        }
        draws
    }

    /// Its quads, then its spheres, drawn, a mesh of each in `stores`, as [`CornellBox::draws`]
    /// draws them. Each draws in the material `material` makes of its index and its material's.
    fn parts_drawn(
        &self,
        stores: &mut Stores,
        material: impl Fn(usize, usize) -> Material,
    ) -> Draws {
        let quads = (self.quads.iter())
            .map(|(name, corners, uvs)| (name, flat(std::iter::once((corners, uvs)))));
        let spheres = (self.spheres.iter()).map(|sphere| (&sphere.material, sphere.vertices()));
        let mut draws = Draws::default();
        for (i, (material_name, vertices)) in quads.chain(spheres).enumerate() {
            let of = (self.materials.iter()).position(|(name, _)| name == material_name);
            let of = of.expect("a part's material");
            draw_triangles(
                stores,
                &mut draws,
                material_name,
                &vertices,
                &material(i, of),
            );
        }
        draws
    }

    /// Where its camera sees from.
    fn viewpoint(&self) -> Viewpoint {
        let (eye, toward, fov) = self.camera;
        let forward = (toward - eye).normalize();
        let right = forward.cross(Vec3::Y).normalize();
        let up = right.cross(forward);
        Viewpoint {
            position: eye.as_dvec3(),
            rotation: Quat::from_mat3(&math::Mat3::from_cols(right, up, -forward)),
            projection: Projection::Perspective {
                fov: math::to_radians(fov),
                near: 0.01,
            },
        }
    }

    fn read(text: &str) -> Self {
        let mut size = None;
        let mut camera = None;
        let mut materials = Vec::new();
        let mut textures: Vec<(String, BoxTexture)> = Vec::new();
        let mut maps = Vec::new();
        let mut quads = Vec::new();
        let mut spheres = Vec::new();
        let mut lights = Vec::new();
        let mut sky = None;
        let numbers = |words: &[&str]| -> Vec<f32> {
            (words.iter())
                .map(|word| word.parse().expect("a number"))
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
                    let size_of = |word: &str| word.parse().expect("a size in pixels");
                    size = Some([size_of(rest[0]), size_of(rest[1])]);
                }
                "camera" => {
                    let read = numbers(rest);
                    let point = |at: usize| Vec3::from_slice(&read[at..at + 3]);
                    camera = Some((point(0), point(3), read[6]));
                }
                "material" => {
                    let read = numbers(&rest[1..]);
                    let color = |at: usize| Vec3::from_slice(&read[at..at + 3]);
                    let finish = Finish::Matte {
                        reflectance: color(0),
                        emission: color(3),
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "metal" | "plastic" => {
                    let read = numbers(&rest[1..]);
                    let (color, roughness) = (Vec3::from_slice(&read[..3]), read[3]);
                    let finish = if kind == "metal" {
                        Finish::Metal { color, roughness }
                    } else {
                        Finish::Plastic { color, roughness }
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "layered" => {
                    let read = numbers(&rest[1..]);
                    assert_eq!(read.len(), 12, "a layered material takes 12 numbers");
                    let finish = Finish::Layered {
                        color: Vec3::from_slice(&read[..3]),
                        metal: read[3],
                        roughness: read[4],
                        ior: read[5],
                        specular: read[6],
                        specular_color: Vec3::from_slice(&read[7..10]),
                        clearcoat: [read[10], read[11]],
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "glass" => {
                    let read = numbers(&rest[1..]);
                    assert!(
                        matches!(read.len(), 5 | 9),
                        "glass takes 5 numbers, or 9 with what it absorbs"
                    );
                    let absorbs =
                        (read.len() == 9).then(|| (Vec3::from_slice(&read[5..8]), read[8]));
                    let finish = Finish::Glass {
                        color: Vec3::from_slice(&read[..3]),
                        roughness: read[3],
                        ior: read[4],
                        absorbs,
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "pane" => {
                    let read = numbers(&rest[1..]);
                    assert_eq!(read.len(), 5, "a pane takes 5 numbers");
                    let finish = Finish::Pane {
                        color: Vec3::from_slice(&read[..3]),
                        roughness: read[3],
                        ior: read[4],
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "texture" => {
                    let size_of = |word: &str| word.parse().expect("a size in texels");
                    let (normal, srgb) = match rest[3] {
                        "normal" => (true, false),
                        "srgb" => (false, true),
                        "data" => (false, false),
                        kind => panic!("no texture of kind {kind:?}"),
                    };
                    let wrap = match rest[4] {
                        "repeat" => Wrap::Repeat,
                        "extend" => Wrap::Clamp,
                        "mirror" => Wrap::Mirror,
                        wrap => panic!("no texture wrapping {wrap:?}"),
                    };
                    let texture = BoxTexture {
                        size: [size_of(rest[1]), size_of(rest[2])],
                        normal,
                        srgb,
                        wrap,
                        texels: Vec::new(),
                    };
                    textures.push((rest[0].to_owned(), texture));
                }
                "texels" => {
                    let (_, texture) = textures.last_mut().expect("texels after a texture");
                    texture.texels.extend(numbers(rest));
                }
                "map" => {
                    let slot = match rest[1] {
                        "color" => Slot::Color,
                        "surface" => Slot::Surface,
                        "normal" => Slot::Normal,
                        "emission" => Slot::Emission,
                        slot => panic!("no map of slot {slot:?}"),
                    };
                    maps.push(BoxMap {
                        material: rest[0].to_owned(),
                        slot,
                        texture: rest[2].to_owned(),
                        scale: rest
                            .get(3)
                            .map_or(1.0, |scale| scale.parse().expect("a scale")),
                    });
                }
                "quad" => {
                    let read = numbers(&rest[1..]);
                    // Each corner's X, Y and Z, or those and its U and V.
                    let stride = match read.len() {
                        12 => 3,
                        20 => 5,
                        count => panic!("a quad of {count} numbers: 12, or 20 with its UVs"),
                    };
                    let corner = |i: usize| Vec3::from_slice(&read[stride * i..stride * i + 3]);
                    let uv = |i: usize| match stride {
                        5 => Vec2::from_slice(&read[stride * i + 3..stride * i + 5]),
                        _ => Vec2::ZERO,
                    };
                    let uvs = std::array::from_fn(uv);
                    quads.push((rest[0].to_owned(), std::array::from_fn(corner), uvs));
                }
                "sphere" => {
                    // Its middle and radius, its columns and rows, and its texture's repeats.
                    let read = numbers(&rest[1..5]);
                    let count = |word: &str| word.parse().expect("a count");
                    let repeats = match rest.len() {
                        7 => Vec2::ONE,
                        9 => Vec2::from_slice(&numbers(&rest[7..9])),
                        count => panic!("a sphere of {} numbers: 6, or 8 with repeats", count - 1),
                    };
                    spheres.push(BoxSphere {
                        material: rest[0].to_owned(),
                        center: Vec3::from_slice(&read[..3]),
                        radius: read[3],
                        segments: count(rest[5]),
                        rings: count(rest[6]),
                        repeats,
                    });
                }
                "point" | "sun" => {
                    // Its size last, if it has one: a point's radius, or the angle a sun spans.
                    let read = numbers(rest);
                    assert!(matches!(read.len(), 6 | 7), "a light of 6 numbers, or 7");
                    let size = read.get(6).copied().unwrap_or(0.0);
                    let (at, color) = (Vec3::from_slice(&read[..3]), Vec3::from_slice(&read[3..6]));
                    let point = kind == "point";
                    lights.push(RenderLight {
                        kind: if point {
                            RenderLightKind::Point
                        } else {
                            RenderLightKind::Directional
                        },
                        position: if point { at } else { Vec3::ZERO },
                        direction: if point { Vec3::NEG_Y } else { at.normalize() },
                        color,
                        range: None,
                        shadow_distance: None,
                        size: if point {
                            size
                        } else {
                            math::to_radians(size) * 0.5
                        },
                    });
                }
                "spot" => {
                    let read = numbers(rest);
                    assert_eq!(read.len(), 11, "a spot takes 11 numbers");
                    let vector = |at: usize| Vec3::from_slice(&read[at..at + 3]);
                    // glTF's cone fades over a thousandth of its cosine at least, as the square of
                    // how far into it. Two thirds of that past Cycles' hard edge, it lights as much.
                    let edge = math::libm::acosf(
                        math::libm::cosf(math::to_radians(read[9])) - 0.001 * 2.0 / 3.0,
                    );
                    lights.push(RenderLight {
                        kind: RenderLightKind::Spot {
                            inner: edge,
                            outer: edge,
                        },
                        position: vector(0),
                        direction: vector(3).normalize(),
                        color: vector(6),
                        range: None,
                        shadow_distance: None,
                        size: read[10],
                    });
                }
                "sky" => {
                    assert_eq!(rest.len(), 22, "a sky takes its size and 20 numbers");
                    let size_of = |word: &str| word.parse().expect("a size in texels");
                    let read: Vec<f64> = (rest[2..].iter())
                        .map(|word| word.parse().expect("a number"))
                        .collect();
                    let color = |at: usize| DVec3::from_slice(&read[at..at + 3]);
                    sky = Some(BoxSky {
                        size: [size_of(rest[0]), size_of(rest[1])],
                        zenith: color(0),
                        horizon: color(3),
                        ground: color(6),
                        glow: color(9),
                        toward_sun: color(12),
                        sun: color(15),
                        radius: read[18],
                        turn: read[19],
                    });
                }
                _ => panic!("no line of the Cornell box starts {kind:?}"),
            }
        }
        Self {
            size: size.expect("a size"),
            camera: camera.expect("a camera"),
            materials,
            textures,
            maps,
            quads,
            spheres,
            lights,
            sky,
        }
    }
}
