//! Kernels that trace rays, held to themselves: a frame traced again shows what it showed.
//!
//! On an M5 Max under KosmicKrisp, one that walks hierarchies can read a wrong value after a walk,
//! in one frame of thousands (docs/DEFECTS.md). `GG_RETRACE` gives how many frames each kernel
//! traces, and without it they're skipped.

use gg_core::math::{DVec3, Mat4, Quat, Vec2, Vec3, Vec4};
use gg_gpu::harness::{self, Tests};
use gg_renderer::{
    Antialiasing, BounceLight, Channel, Clearcoat, Draws, Fog, Material, MeshDraw, ModelMesh,
    ModelVertex, Projection, Reflections, RenderLight, RenderLightKind, Renderer, Settings, Sheen,
    SkinVertex, SkyImage, Tracing, Translucency, ViewMode, Viewpoint, Volume,
};

use crate::support::*;

/// What takes each kernel, or each way through it. The scene and its frames go by these words.
const SHOWN: [&str; 12] = [
    "paths",
    "paths with coats",
    "paths with lights of a size",
    "paths with coats and lights of a size",
    "paths with sheens, coats and lights of a size",
    "paths in fog with sheens, coats and lights of a size",
    "probes",
    "close-range light",
    "reflections",
    "reflections with lamps' shadows",
    "reflections over lobes",
    "reflections over lobes with lamps' shadows",
];

/// The pixels a side of the view.
const SIZE: u32 = 192;

/// How many frames a run takes. A cut starts it, in a frame without bounce light: so no history holds what
/// a frame before got wrong, and probes, which a cut keeps, start over in the next.
const RUN: usize = 8;

/// Frames after which those that show `shown` repeat: TAA's 8 offsets, and the 64 turns of the
/// noise of rays over lobes. Under TAA, which lobes take, the noise by which a pixel picks its shadow
/// map turns only once a cut.
fn period(shown: &str) -> usize {
    RUN * if shown.contains("lobes") { 64 } else { 8 }
}

/// Down at the floor, which shows what's above and behind the view.
const VIEW: Viewpoint = Viewpoint {
    position: DVec3::new(0.0, -1.0, 3.5),
    rotation: Quat::from_xyzw(-0.461_810, 0.0, 0.0, 0.886_979),
    projection: Projection::Perspective {
        fov: 1.2,
        near: 0.05,
    },
};

/// Runs a test for each of [`SHOWN`], each way of tracing.
pub(crate) fn run(tests: &mut Tests) {
    const NAME: &str = "frames_traced_again_stay_the_same";
    let Some(frames) = std::env::var_os("GG_RETRACE") else {
        return tests.skip(NAME, "GG_RETRACE gives no count of frames");
    };
    let frames = (frames.to_str().and_then(|frames| frames.parse().ok()))
        .expect("GG_RETRACE is a count of frames");
    // As the GPU traces best, which on a Mac is by its hardware, then walking hierarchies.
    for (tracing, how) in [
        (Tracing::Best, ""),
        (Tracing::Walked, " walking hierarchies"),
    ] {
        for shown in SHOWN {
            tests.run(&format!("{NAME}: {shown}{how}"), || {
                stay_the_same(shown, frames, tracing);
            });
        }
    }
}

/// Holds `frames` frames, bit by bit, to three periods traced before them: to what two of the three
/// show, as one may be wrong itself.
fn stay_the_same(shown: &str, frames: usize, tracing: Tracing) {
    let settings = Settings {
        tracing,
        bounce_light: true,
        gathers_light: shown == "close-range light",
        watched: true,
        ..settings(None)
    };
    let mut renderer = Renderer::headless_on(&harness::instance(), &settings, SIZE, SIZE)
        .expect("any GPU walks hierarchies");
    renderer.read_light(true);
    let mut stores = Stores::default();
    let draws = scene(shown, &mut stores);
    settle(&mut renderer, &mut stores, filling([SIZE; 2]), VIEW, &draws);
    let mut next = 0;
    let mut trace = |light: &mut Vec<u8>, bare: bool| {
        trace(shown, &mut renderer, &mut stores, &draws, next, bare);
        next += 1;
        let read = renderer.light_read().expect("a wait for the frame");
        let read = read.expect("the frame read the view's light back");
        light.resize(read.bytes() as usize, 0);
        read.read_into(light).expect("the view's light");
    };
    // The lamps' shadows and the sky's light settle first.
    let mut light = Vec::new();
    let period = period(shown);
    (0..2 * period).for_each(|_| trace(&mut light, false));
    let mut periods = [(); 3].map(|()| vec![Vec::new(); period]);
    (periods.iter_mut().flatten()).for_each(|light| trace(light, false));
    let [first, second, third] = periods;
    let held: Vec<_> = (first.into_iter().zip(second).zip(third))
        .map(|((first, second), third)| if second == third { third } else { first })
        .collect();
    // Where the kernel doesn't run, or shows nothing, no frame could come out wrong.
    (0..period).for_each(|_| trace(&mut light, true));
    let shows = off(&light, &held[period - 1]);
    assert!(shows > 1000, "{shown}: it shows at only {shows} pixels");
    // So that the frames that count follow a period like those held.
    (0..period).for_each(|_| trace(&mut light, false));
    // A frame after a wrong one may only hold what that one got wrong.
    let (mut wrong, mut was_wrong) = (0, false);
    for frame in 0..frames {
        trace(&mut light, false);
        let off = off(&light, &held[frame % period]);
        let is_wrong = off > 0;
        if is_wrong && !was_wrong {
            println!("  {shown}: frame {frame} is off at {off} pixels");
            wrong += 1;
        }
        was_wrong = is_wrong;
    }
    shut_down(renderer);
    assert!(
        wrong == 0,
        "{shown}: {wrong} of {frames} frames came out wrong"
    );
}

/// How many pixels of a view's light differ from another's.
fn off(light: &[u8], held: &[u8]) -> usize {
    let pixels = light.as_chunks::<8>().0.iter().zip(held.as_chunks::<8>().0);
    pixels.filter(|(now, then)| now != then).count()
}

/// Renders frame `frame`, or as many as its paths take. A `bare` one goes without the kernel.
fn trace(
    shown: &str,
    renderer: &mut Renderer,
    stores: &mut Stores,
    draws: &Draws,
    frame: usize,
    bare: bool,
) {
    const SAMPLES: u32 = 4;
    let paths = shown.starts_with("paths");
    for _ in 0..100 {
        let mut data = stores.data(filling([SIZE; 2]), VIEW, draws);
        // After a cut, a bare frame would trace no ray, which would leave the noise a turn behind.
        data.cut = frame.is_multiple_of(RUN) && !bare;
        let bounce_light = (!data.cut).then_some(BounceLight { spacing: 0.5 });
        if paths && !bare {
            // Paths start over as their bounces change.
            data.view_mode = Some(ViewMode::PathTraced {
                samples: Some(SAMPLES),
                bounces: 3 + frame as u32 % 2,
            });
        } else if shown == "probes" {
            data.bounce_light = bounce_light.filter(|_| !bare);
            data.view_mode = Some(ViewMode::Shading(Channel::BounceLight));
        } else if shown == "close-range light" {
            data.bounce_light = bounce_light.filter(|_| !bare);
        } else if !paths {
            data.reflections = Some(Reflections {
                ray_traced: !bare,
                ..Reflections::default()
            });
            if shown.contains("lobes") {
                data.antialiasing = Antialiasing::Taa;
                // Without a sky, nothing reflects but under bounce light.
                data.bounce_light = bounce_light;
            }
        }
        render_without_ui(renderer, data);
        if !paths || bare || renderer.path_traced() == Some(SAMPLES) {
            return;
        }
    }
    panic!("{:?} of {SAMPLES} paths", renderer.path_traced());
}

/// A glossy floor and balls, some of glass, some that glow and some that let light through, between
/// walls: most of it beside and behind the view, past the sun's shadow maps. Half its ceiling is
/// open. A posed panel stands among the balls, which a Mac's rays walk besides what its hardware
/// finds.
fn scene(shown: &str, stores: &mut Stores) -> Draws {
    let lobes = shown.contains("lobes");
    let of = |color: Vec3, metal: f32, roughness: f32| Material {
        base_color: color.extend(1.0),
        workflow: metallic(metal, roughness),
        ..Material::default()
    };
    let mut paint = of(Vec3::new(0.8, 0.05, 0.05), 0.0, 0.4);
    paint.clearcoat = shown.contains("coats").then(Clearcoat::default);
    paint.sheen = shown.contains("sheens").then(Sheen::default);
    let through = !shown.starts_with("paths") || shown.contains("sheens");
    paint.translucency = through.then(Translucency::default);
    let mut glass = of(Vec3::new(0.8, 0.9, 0.8), 0.0, 0.0);
    glass.transmission = 1.0;
    glass.volume = Some(Volume {
        attenuation_color: Vec3::new(0.5, 0.8, 0.6),
        attenuation_distance: 1.0,
    });
    let mut glow = of(Vec3::ZERO, 0.0, 1.0);
    glow.emissive = Vec3::new(2.0, 1.5, 0.5);
    let mirror = of(Vec3::splat(0.9), 1.0, if lobes { 0.3 } else { 0.0 });
    let materials = [mirror, of(Vec3::splat(0.8), 0.0, 1.0), paint, glass, glow];
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 24, 32);
    let [floor, wall, paint, glass, glow] = std::array::from_fn(|i| {
        let material = stores.materials.add(&materials[i]);
        let mesh = if i < 2 { square } else { ball };
        MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
    });
    let mut draws = Draws::default();
    draws.push_draw(facing_up(9.0, Vec3::new(0.0, -4.5, 0.0)), &floor, 0);
    for way in [Vec3::X, Vec3::Y, Vec3::Z]
        .into_iter()
        .flat_map(|way| [way, -way])
    {
        let turned = Quat::from_rotation_arc(Vec3::Z, -way);
        let scale = Vec3::new(10.0, if way.y > 0.0 { 5.0 } else { 10.0 }, 1.0);
        let at = Mat4::from_scale_rotation_translation(scale, turned, way * 5.0);
        draws.push_draw(at, &wall, 0);
    }
    for i in 0..12 {
        let round = Quat::from_rotation_y(i as f32 * 2.4) * Vec3::X * 3.0;
        let at = Mat4::from_translation(round + Vec3::Y * (i as f32 * 0.6 - 3.5));
        draws.push_draw(at, [&paint, &paint, &glass, &glow][i % 4], 0);
    }
    let corner = |x: f32, y: f32| ModelVertex {
        position: Vec3::new(x, y, 0.0),
        uv: Vec2::ZERO,
        color: Vec4::ONE,
        normal: Vec3::Z,
        tangent: Vec4::X,
    };
    let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(x, y)| corner(x, y));
    let skin = vec![SkinVertex::new([0; 4], [1.0, 0.0, 0.0, 0.0]); 4];
    let indices = vec![0, 1, 2, 0, 2, 3];
    let reach = [Vec3::splat(-3.0), Vec3::splat(3.0)];
    let panel = ModelMesh::pack_skinned("panel", &corners, indices, Vec::new(), skin, reach);
    let panel = (stores.meshes).add_model("panel", &panel.expect("a mesh"));
    let panel = panel.expect("a mesh");
    let both = stores.materials.add(&Material {
        double_sided: true,
        ..of(Vec3::new(0.2, 0.3, 0.8), 0.0, 0.6)
    });
    let posed = MeshDraw::with_material(panel, both, &stores.materials, &mut stores.shaders);
    draws.push_draw(Mat4::from_translation(Vec3::new(0.0, -1.5, 0.0)), &posed, 0);
    draws.skin(panel, [Mat4::from_rotation_y(0.7)]);
    let shadowing = !shown.starts_with("reflections") || shown.contains("lamps");
    let lamp = |position: Vec3, candela: f32| RenderLight {
        kind: RenderLightKind::Point,
        position,
        color: Vec3::splat(candela),
        range: Some(30.0),
        shadow_distance: shadowing.then_some(100.0),
        size: if shown.contains("size") { 0.05 } else { 0.0 },
        ..sun(Vec3::NEG_Y, None)
    };
    stores.fog = shown.contains("fog").then(|| Fog {
        density: 0.1,
        ..Fog::default()
    });
    stores.lights = vec![
        sun(Vec3::new(0.3, -1.0, 0.2), Some(3.0)),
        lamp(Vec3::new(0.6, 0.3, -0.4), 12.0),
        lamp(Vec3::new(-2.0, 1.0, 2.0), 8.0),
        // Beside a ball, where probes' rays go on over what they find.
        lamp(Vec3::new(2.1, -0.9, 1.9), 8.0),
    ];
    // TAA turns the noise of the raster's sky light once a cut, so that repeats after 576 frames.
    let sky = |x, _| [0.2 + 0.05 * x as f32, 0.3, 0.5];
    stores.sky = (!lobes).then(|| SkyImage {
        texture: sky_texture(&mut stores.textures, [8, 4], sky),
        luminance: 1.0,
        rotation: 0.0,
    });
    draws
}
