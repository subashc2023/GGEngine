//! Shared helpers for the renderer's GPU tests.

use std::f32::consts::FRAC_PI_2;
use std::f32::consts::PI;
use std::fs;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_diag::Code;
use gg_gpu::ColorSpace;
use gg_gpu::harness;
use gg_renderer::{
    AmbientOcclusion, Antialiasing, Atmosphere, Blend, ColorGrading, DEFAULT_UPLOAD_BUDGET,
    DisplayOutput, DrawCounts, Draws, Fog, Hdr, Lens, MAX_MESHLET_TRIANGLES, MAX_MESHLET_VERTICES,
    Materials, Mesh, MeshDraw, Meshes, Meshlet, Meshlets, ModelMesh, ModelVertex, PackedVertex,
    Projection, Reflections, RenderData, RenderLight, RenderLightKind, Renderer, Scene, Settings,
    Shader, Shaders, ShadowQuality, SkyImage, TRACED_BOUNCES, Texels, Texture, Textures,
    Tonemapper, Tracing, UploadPath, Uploads, ViewMode, Viewpoint, Viewport, Vulkan, Workflow,
};

/// The tests' clear color, linear RGBA.
pub(crate) const CLEAR: [f32; 4] = [0.02, 0.03, 0.05, 1.0];

/// A small upload budget, in bytes a frame, so a test's larger assets take several frames.
pub(crate) const SMALL_BUDGET: u64 = 64 << 10;

/// Vulkan under validation, loading as a run loads it, for a test of a renderer's own start. Others
/// share [`harness::instance`].
pub(crate) fn vulkan() -> Vulkan {
    Vulkan::load("renderer gpu tests", true, false)
}

/// Settings that upload by `uploads` if given, else by the GPU's best way.
pub(crate) fn settings(uploads: Option<UploadPath>) -> Settings<'static> {
    Settings {
        gpu: gg_renderer::GpuChoice::Best,
        vsync: false,
        uploads,
        mesh_shaders: None,
        tracing: Tracing::Best,
        bounce_light: false,
        micromaps: None,
        visibility_buffer: true,
        gathers_light: false,
        half_size_occlusion: None,
        reflection_rays: None,
        upload_budget: DEFAULT_UPLOAD_BUDGET,
        shaders: &[],
        stand_in_after: None,
        pipeline_cache: None,
        pipeline_cache_file: None,
        capture: None,
        watched: false,
        most_skipped: None,
    }
}

pub(crate) fn renderer(width: u32, height: u32) -> Renderer {
    renderer_uploading(width, height, None)
}

/// [`renderer`], computing ambient occlusion at half the view's size if `half`, else at its own.
pub(crate) fn renderer_occluding(width: u32, height: u32, half: bool) -> Renderer {
    let settings = Settings {
        half_size_occlusion: Some(half),
        ..settings(None)
    };
    Renderer::headless_on(&harness::instance(), &settings, width, height).expect("a renderer")
}

/// [`renderer`], uploading by `uploads` if given.
pub(crate) fn renderer_uploading(width: u32, height: u32, uploads: Option<UploadPath>) -> Renderer {
    renderer_within(width, height, uploads, DEFAULT_UPLOAD_BUDGET)
}

/// [`renderer_uploading`], copying at most `budget` bytes a frame.
pub(crate) fn renderer_within(
    width: u32,
    height: u32,
    uploads: Option<UploadPath>,
    budget: u64,
) -> Renderer {
    let settings = Settings {
        upload_budget: budget,
        ..settings(uploads)
    };
    let instance = harness::instance();
    let renderer = Renderer::headless_on(&instance, &settings, width, height).expect("a renderer");
    if let Some(uploads) = uploads {
        assert_eq!(
            renderer.upload_path(),
            uploads,
            "the renderer uploads as asked"
        );
    }
    renderer
}

pub(crate) fn shader(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/shaders")
        .join(file)
}

/// A test's assets, their uploads, and what its frames shade with.
///
/// It also holds no draws, which serve as the canvas.
#[derive(Default)]
pub(crate) struct Stores {
    pub(crate) meshes: Meshes,
    pub(crate) shaders: Shaders,
    pub(crate) textures: Textures,
    pub(crate) materials: Materials,
    pub(crate) scene: Scene,
    pub(crate) uploads: Uploads,
    pub(crate) lights: Vec<RenderLight>,
    pub(crate) sky: Option<SkyImage>,
    pub(crate) atmosphere: Option<Atmosphere>,
    pub(crate) ambient_occlusion: Option<AmbientOcclusion>,
    pub(crate) reflections: Option<Reflections>,
    pub(crate) fog: Option<Fog>,
    pub(crate) none: Draws,
}

impl Stores {
    /// A frame cleared to [`CLEAR`], with the stores' lighting and the uploads since the last.
    /// It has no canvas, picks, outline or post-processing. Its time is 0, and its exposure a
    /// fixed 1.
    pub(crate) fn data<'a>(
        &'a mut self,
        viewport: Viewport,
        viewpoint: Viewpoint,
        draws: &'a Draws,
    ) -> RenderData<'a> {
        let Self {
            meshes,
            shaders,
            textures,
            materials,
            scene,
            uploads,
            lights,
            sky,
            atmosphere,
            ambient_occlusion,
            reflections,
            fog,
            none,
        } = self;
        uploads.take(meshes, shaders, textures, materials);
        uploads.take_scene(scene);
        RenderData {
            clear_color: CLEAR,
            tonemapper: Tonemapper::None,
            display: DisplayOutput::default(),
            antialiasing: Antialiasing::None,
            render_scale: 1.0,
            frame_time: None,
            exposure: 1.0,
            emission_luminance: None,
            auto_exposure: None,
            from_viewport: false,
            time: 0.0,
            lights,
            sky: *sky,
            atmosphere: *atmosphere,
            bloom: 0.0,
            color_grading: ColorGrading::IDENTITY,
            ambient_occlusion: *ambient_occlusion,
            bounce_light: None,
            fog: *fog,
            reflections: *reflections,
            depth_of_field: None,
            motion_blur: None,
            shadow_quality: ShadowQuality::default(),
            lens: Lens::NONE,
            view_blur: 0.0,
            viewport,
            viewpoint,
            origin: DVec3::ZERO,
            cut: false,
            jumped: false,
            uploads,
            draws,
            canvas: none,
            picks: &[],
            read_picks: true,
            outline: None,
            read_view: false,
            list_images: false,
            pixels: None,
            view_mode: None,
        }
    }
}

/// Renders until every mesh and texture added is drawable.
///
/// Through a transfer queue, that takes more than a frame.
pub(crate) fn settle(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
) {
    for _ in 0..200 {
        render_without_ui(renderer, stores.data(viewport, viewpoint, draws));
        if renderer.streaming().is_empty() {
            return;
        }
    }
    panic!(
        "still streaming after 200 frames: {:?}",
        renderer.streaming()
    );
}

/// Whether the GPU is lavapipe, which draws on the CPU: a frame that settles bounce light takes one of
/// its threads about a second.
pub(crate) fn on_lavapipe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let renderer = renderer(1, 1);
        let on = renderer.gpu_name().contains("llvmpipe");
        shut_down(renderer);
        on
    })
}

/// `full` frames or paths, or `few` on lavapipe, for a test that spends minutes there converging
/// further than its bounds need.
///
/// Choose `few` by breaking what the test holds: it must still fail.
pub(crate) fn unless_lavapipe(full: u32, few: u32) -> u32 {
    if on_lavapipe() { few } else { full }
}

pub(crate) fn filling(size: [u32; 2]) -> Viewport {
    Viewport {
        origin: [0, 0],
        size,
    }
}

pub(crate) fn pixel_at(frame: &[u8], width: u32, [x, y]: [u32; 2]) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    <[u8; 4]>::try_from(&frame[at..at + 4]).expect("a pixel")
}

/// Whether two pixels are within 1 a channel, because sRGB encoding may round.
pub(crate) fn close(pixel: [u8; 4], color: [u8; 4]) -> bool {
    pixel.iter().zip(color).all(|(&a, b)| a.abs_diff(b) <= 1)
}

/// How many events of `code` the JSON log at `log` holds.
pub(crate) fn logged(log: &Path, code: Code) -> usize {
    let log = fs::read_to_string(log).expect("the JSON log");
    log.matches(&format!("\"code\":\"{code}\"")).count()
}

/// `CLEAR`, sRGB-encoded, as a frame reads back.
///
/// Compare by [`close`]: lavapipe rounds it otherwise.
pub(crate) const CLEARED: [u8; 4] = [39, 48, 63, 255];

/// A linear channel in 8-bit sRGB, as the frame's target encodes it.
pub(crate) fn encoded(linear: f32) -> u8 {
    level(linear).round() as u8
}

/// A linear channel in 8-bit sRGB's levels, unrounded, and past 255 for light past white.
pub(crate) fn level(linear: f32) -> f32 {
    math::linear_to_srgb(linear) * 255.0
}

/// A unit square of positions, as `flat_color.slang` takes them.
pub(crate) fn square(meshes: &mut Meshes) -> Mesh<[f32; 3]> {
    let corners = [
        [-0.5, -0.5, 0.0],
        [0.5, -0.5, 0.0],
        [0.5, 0.5, 0.0],
        [-0.5, 0.5, 0.0],
    ];
    meshes
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh")
}

/// `flat_color.slang`, opaque: positions, and a color a draw.
pub(crate) fn flat_shader(shaders: &mut Shaders) -> Shader<[f32; 3], Vec4> {
    shaders
        .add("flat color", &shader("flat_color.slang"), Blend::Opaque)
        .expect("a shader")
}

pub(crate) fn metallic(metallic: f32, roughness: f32) -> Workflow {
    Workflow::MetallicRoughness {
        metallic,
        roughness,
    }
}

/// A model's mesh of one level.
pub(crate) fn add_model(
    meshes: &mut Meshes,
    name: &str,
    vertices: &[ModelVertex],
    indices: &[u32],
) -> Mesh<PackedVertex> {
    let packed = ModelMesh::pack(name, vertices, indices.to_vec(), Vec::new());
    let mut packed = packed.expect("a mesh");
    if CUT_MESHLETS.load(Ordering::Relaxed) {
        cut_meshlets(&mut packed);
    }
    meshes.add_model(name, &packed).expect("a mesh")
}

/// Whether [`add_model`] cuts meshlets, for `main`'s second run of the shading tests.
///
/// It can be a global because the tests run in turn.
pub(crate) static CUT_MESHLETS: AtomicBool = AtomicBool::new(false);

/// A model's unit square facing +Z, counterclockwise, its texture upright, its tangent +X.
pub(crate) fn model_square(meshes: &mut Meshes) -> Mesh<PackedVertex> {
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
    add_model(meshes, "model square", &corners, &[0, 1, 2, 2, 3, 0])
}

/// A BC7 block of one sRGB `color`, whose channels are all odd.
///
/// The block is mode 6, with both endpoints `color` (7 bits a channel plus a shared low bit) and
/// every index 0. Its bits, from the least:
///
/// - the mode, bit 6 set;
/// - each channel's two endpoints, RGBA;
/// - the shared bits;
/// - the indices.
pub(crate) fn bc7_block(color: [u8; 4]) -> [u8; 16] {
    assert!(color.iter().all(|channel| channel % 2 == 1), "{color:?}");
    let mut bits = 1u128 << 6;
    for (i, channel) in color.into_iter().enumerate() {
        let high = u128::from(channel >> 1);
        bits |= high << (7 + 14 * i) | high << (14 + 14 * i);
    }
    // Both endpoints' shared low bits.
    bits |= 0b11 << 63;
    bits.to_le_bytes()
}

/// A viewpoint of a unit to a pixel, from the middle of a view `height` pixels high.
pub(crate) fn pixel_viewpoint(height: u32) -> Viewpoint {
    Viewpoint {
        projection: Projection::Orthographic {
            height: height as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    }
}

/// Draws of `colors` as columns of even widths, left to right, over a view of `size` pixels seen
/// from [`pixel_viewpoint`].
pub(crate) fn columns(stores: &mut Stores, size: [u32; 2], colors: &[Vec3]) -> Draws {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let [width, height] = size.map(|side| side as f32);
    let column = width / colors.len() as f32;
    let mut draws = Draws::default();
    for (i, color) in colors.iter().enumerate() {
        let middle = (i as f32 + 0.5) * column - width / 2.0;
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(column, height, 1.0),
            Quat::IDENTITY,
            Vec3::new(middle, 0.0, 0.0),
        );
        draws.push(square, flat, at, color.extend(1.0));
    }
    draws
}

/// A headless renderer's last frame in `space` as linear light, SDR's white at 1.
///
/// The frame showed `hdr`. ST 2084's and BT.2087's inverses decode HDR10.
pub(crate) fn frame_light(renderer: &mut Renderer, space: ColorSpace, hdr: Hdr) -> Vec<Vec3> {
    let pixels = frame_pixels(renderer);
    match space {
        ColorSpace::Srgb => {
            let chunks = pixels.as_chunks::<4>().0.iter();
            chunks
                .map(|&[r, g, b, _]| Vec3::from([r, g, b].map(decoded)))
                .collect()
        }
        ColorSpace::ScRgb => {
            let white = hdr.paper_white / ColorSpace::SCRGB_ONE;
            let chunks = pixels.as_chunks::<8>().0.iter();
            chunks
                .map(|pixel| {
                    let at =
                        |i: usize| math::from_half(u16::from_le_bytes([pixel[i], pixel[i + 1]]));
                    Vec3::new(at(0), at(2), at(4)) / white
                })
                .collect()
        }
        ColorSpace::Hdr10 => {
            // In nits.
            let decoded = |code: u32| {
                let p = math::libm::powf(code as f32 / 1023.0, 1.0 / 78.84375);
                let ratio = (p - 0.835_937_5).max(0.0) / (18.851_563 - 18.6875 * p);
                10_000.0 * math::libm::powf(ratio, 1.0 / 0.159_301_76)
            };
            let chunks = pixels.as_chunks::<4>().0.iter();
            chunks
                .map(|&pixel| {
                    let word = u32::from_le_bytes(pixel);
                    let [r, g, b] = [0, 10, 20].map(|shift| decoded((word >> shift) & 1023));
                    let light = Vec3::new(
                        1.660_491 * r - 0.587_641 * g - 0.072_850 * b,
                        -0.124_550 * r + 1.132_9 * g - 0.008_349 * b,
                        -0.018_151 * r - 0.100_579 * g + 1.118_73 * b,
                    );
                    light / hdr.paper_white
                })
                .collect()
        }
    }
}

/// The most any channel of two frames' pixels differ by.
pub(crate) fn apart(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    (a.iter().zip(b))
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0)
}

/// Renders `frame` until its exposure settles, and returns that frame.
///
/// Settled means the exposure moves under a thousandth of a stop over three frames, with its
/// meterings two frames late. Panics past 100 frames.
pub(crate) fn settled(
    stores: &mut Stores,
    frame: &mut impl FnMut(&mut Stores) -> (Vec<u8>, f32),
) -> (Vec<u8>, f32) {
    let mut last = frame(stores).1;
    let mut still = 0;
    for _ in 0..100 {
        let next = frame(stores);
        still = if math::libm::log2f(next.1 / last).abs() < 1e-3 {
            still + 1
        } else {
            0
        };
        if still == 2 {
            return next;
        }
        last = next.1;
    }
    panic!("the exposure still moves after 100 frames: {last}");
}

/// Lays `frames`, each `width` by `height`, side by side in a row, like a reference holds them.
pub(crate) fn side_by_side_of(frames: &[&[u8]], width: u32, height: u32) -> Vec<u8> {
    let row = (width * 4) as usize;
    (0..height as usize)
        .flat_map(|y| {
            frames
                .iter()
                .flat_map(move |frame| &frame[y * row..(y + 1) * row])
        })
        .copied()
        .collect()
}

/// A model's sphere of `radius` about the origin, `rings` from pole to pole and `segments` around.
///
/// Normals point out, and tangents point eastward along latitude.
pub(crate) fn sphere(
    meshes: &mut Meshes,
    radius: f32,
    rings: u32,
    segments: u32,
) -> Mesh<PackedVertex> {
    let (vertices, indices) = sphere_of(radius, rings, segments);
    add_model(meshes, "sphere", &vertices, &indices)
}

/// The vertices and indices of [`sphere`]'s mesh.
pub(crate) fn sphere_of(radius: f32, rings: u32, segments: u32) -> (Vec<ModelVertex>, Vec<u32>) {
    use math::libm::{cosf, sinf};
    let mut vertices = Vec::new();
    for ring in 0..=rings {
        let polar = PI * ring as f32 / rings as f32;
        for segment in 0..=segments {
            let around = 2.0 * PI * segment as f32 / segments as f32;
            let normal = Vec3::new(
                sinf(polar) * cosf(around),
                cosf(polar),
                -sinf(polar) * sinf(around),
            );
            vertices.push(ModelVertex {
                position: normal * radius,
                uv: Vec2::new(segment as f32 / segments as f32, ring as f32 / rings as f32),
                color: Vec4::ONE,
                normal,
                tangent: Vec4::new(-sinf(around), 0.0, -cosf(around), 1.0),
            });
        }
    }
    let mut indices = Vec::new();
    let across = segments + 1;
    for ring in 0..rings {
        for segment in 0..segments {
            let at = ring * across + segment;
            let (below, next) = (at + across, at + 1);
            indices.extend_from_slice(&[at, below, next, next, below, below + 1]);
        }
    }
    (vertices, indices)
}

/// A sky's texture of `size` texels, each `texel(x, y)`'s linear RGB, made by [`sky_pixels`].
pub(crate) fn sky_texture(
    textures: &mut Textures,
    size: [u32; 2],
    texel: impl Fn(u32, u32) -> [f32; 3],
) -> Texture {
    textures
        .add("sky", size, sky_pixels(size, texel), Texels::Hdr)
        .expect("a sky")
}

/// The pixels of a sky's image of `size` texels, each `texel(x, y)`'s linear RGB with alpha 1.
///
/// The pixels are laid out the way [`Texels::Hdr`] takes them.
pub(crate) fn sky_pixels(size: [u32; 2], texel: impl Fn(u32, u32) -> [f32; 3]) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..size[1] {
        for x in 0..size[0] {
            let [r, g, b] = texel(x, y);
            for channel in [r, g, b, 1.0] {
                pixels.extend(math::to_half(channel).to_ne_bytes());
            }
        }
    }
    pixels
}

/// Whether [`tracing_renderer`] traces by walking hierarchies, for `main`'s second run of the path
/// tracer's tests.
///
/// It can be a global because the tests run in turn.
pub(crate) static WALKED: AtomicBool = AtomicBool::new(false);

/// A renderer of `width` by `height` pixels that traces paths: through ray queries, or by walking
/// hierarchies while [`WALKED`] is set.
///
/// Returns `None` for ray queries on a GPU without them, after marking the test ignored.
pub(crate) fn tracing_renderer(width: u32, height: u32) -> Option<Renderer> {
    renderer_tracing(width, height, None)
}

/// [`tracing_renderer`], whose reflections trace about `rays` rays a frame through the scene, if
/// given.
pub(crate) fn renderer_tracing(width: u32, height: u32, rays: Option<u32>) -> Option<Renderer> {
    let tracing = if WALKED.load(Ordering::Relaxed) {
        Tracing::Walked
    } else {
        Tracing::Queried
    };
    let settings = Settings {
        tracing,
        reflection_rays: rays,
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

/// Renders the stores' frame showing paths traced, `samples` a pixel, [`TRACED_BOUNCES`] bounces
/// each, until each pixel has taken them all, and returns its pixels.
///
/// A frame takes a path a pixel at least, except while a walk waits for a mesh's hierarchy: a GPU
/// with a transfer queue copies it over a frame or more, more under load.
pub(crate) fn traced(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
    samples: u32,
) -> Vec<u8> {
    let frames = samples + 100;
    for _ in 0..frames {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(samples),
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        if renderer.path_traced() == Some(samples) {
            return frame_pixels(renderer);
        }
    }
    panic!(
        "{:?} of {samples} paths a pixel after {frames} frames",
        renderer.path_traced()
    );
}

/// The light paths traced find in the stores' frame of `view`, `samples` paths a pixel and
/// `bounces` bounces each, once each pixel has taken them all: each pixel's mean, top row first.
pub(crate) fn traced_light(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    samples: u32,
    bounces: u32,
) -> Vec<Vec3> {
    let (viewport, viewpoint, draws) = view;
    let frames = samples + 100;
    for _ in 0..frames {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(samples),
                bounces,
            }),
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        if renderer.path_traced() != Some(samples) {
            continue;
        }
        return light_read(renderer);
    }
    panic!(
        "{:?} of {samples} paths a pixel after {frames} frames",
        renderer.path_traced()
    );
}

/// The view's light the last frame read back ([`Renderer::read_light`]): each pixel's linear RGB,
/// top row first.
pub(crate) fn light_read(renderer: &Renderer) -> Vec<Vec3> {
    let read = renderer.light_read().expect("a wait for the frame");
    let read = read.expect("the frame read the view's light back");
    let mut bytes = vec![0; read.bytes() as usize];
    read.read_into(&mut bytes).expect("the view's light");
    (bytes.as_chunks::<8>().0.iter())
        .map(|pixel| {
            let half = |at: usize| math::from_half(u16::from_le_bytes([pixel[at], pixel[at + 1]]));
            Vec3::new(half(0), half(2), half(4))
        })
        .collect()
}

/// The pixels of a PFM of RGB, top row first, and its size.
fn read_pfm(bytes: &[u8]) -> ([u32; 2], Vec<Vec3>) {
    // Three lines: PF, the width and height, and a scale, negative for little-endian floats.
    let mut parts = bytes.splitn(4, |&byte| byte == b'\n');
    let mut line = || std::str::from_utf8(parts.next().expect("a PFM's line")).expect("text");
    assert_eq!(line(), "PF", "a PFM of RGB");
    let size: Vec<u32> = (line().split_whitespace())
        .map(|side| side.parse().expect("a size"))
        .collect();
    let scale: f32 = line().trim().parse().expect("a scale");
    assert!(scale < 0.0, "a PFM of little-endian floats");
    let floats = parts.next().expect("a PFM's pixels");
    let [width, height] = [size[0], size[1]];
    let mut pixels: Vec<Vec3> = (floats.as_chunks::<12>().0.iter())
        .map(|pixel| {
            let channel =
                |at: usize| f32::from_le_bytes(pixel[at..at + 4].try_into().expect("four bytes"));
            Vec3::new(channel(0), channel(4), channel(8))
        })
        .collect();
    assert_eq!(pixels.len(), (width * height) as usize, "a PFM's pixels");
    // A PFM's rows run from the bottom.
    let rows: Vec<Vec<Vec3>> = (pixels.chunks(width as usize).rev())
        .map(<[Vec3]>::to_vec)
        .collect();
    pixels = rows.concat();
    ([width, height], pixels)
}

/// Reads a PFM reference image from `tests/references/<file>`, top row first, and its size.
pub(crate) fn load_pfm(file: &str) -> ([u32; 2], Vec<Vec3>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/references")
        .join(file);
    let bytes = fs::read(&path).unwrap_or_else(|error| {
        panic!("can't read {}: {error}", path.display());
    });
    read_pfm(&bytes)
}

/// Writes `pixels`, RGB of `size`, top row first, as a PFM.
pub(crate) fn write_pfm(path: &Path, size: [u32; 2], pixels: &[Vec3]) {
    let mut bytes = format!("PF\n{} {}\n-1.0\n", size[0], size[1]).into_bytes();
    for row in pixels.chunks(size[0] as usize).rev() {
        for channel in row.iter().flat_map(|pixel| pixel.to_array()) {
            bytes.extend_from_slice(&channel.to_le_bytes());
        }
    }
    fs::write(path, bytes).expect("a PFM written");
}

/// The linear mean of each channel over the square of pixels `2 * half + 1` across about `center`,
/// in a frame `width` pixels wide.
pub(crate) fn linear_mean(frame: &[u8], width: u32, center: [u32; 2], half: u32) -> Vec3 {
    let mut sum = Vec3::ZERO;
    for y in center[1] - half..=center[1] + half {
        for x in center[0] - half..=center[0] + half {
            let [r, g, b, _] = pixel_at(frame, width, [x, y]);
            sum += Vec3::new(decoded(r), decoded(g), decoded(b));
        }
    }
    sum / ((2 * half + 1) * (2 * half + 1)) as f32
}

/// The mean of `light`, as [`light_read`] gives it, `width` pixels across, over the square of
/// pixels `half` either side of `center`.
pub(crate) fn light_mean(light: &[Vec3], width: u32, center: [u32; 2], half: u32) -> Vec3 {
    let mut sum = Vec3::ZERO;
    for y in center[1] - half..=center[1] + half {
        for x in center[0] - half..=center[0] + half {
            sum += light[(y * width + x) as usize];
        }
    }
    sum / ((2 * half + 1) * (2 * half + 1)) as f32
}

/// Rec. 709's luminance of linear `color`.
pub(crate) fn luminance(color: Vec3) -> f32 {
    color.dot(Vec3::new(0.2126, 0.7152, 0.0722))
}

/// The pixel of a view `size` pixels across and down that `viewpoint` sees `at` at.
pub(crate) fn pixel_of(viewpoint: Viewpoint, size: [u32; 2], at: Vec3) -> [u32; 2] {
    let [width, height] = size.map(|side| side as f32);
    let clip = viewpoint.view_projection(width / height) * at.extend(1.0);
    let ndc = Vec2::new(clip.x, clip.y) / clip.w;
    let pixel = (ndc + 1.0) / 2.0 * Vec2::new(width, height);
    [pixel.x as u32, pixel.y as u32]
}

/// The unit way toward a sun `elevation` above the horizon, `azimuth` round from -Z toward +X.
pub(crate) fn toward_sun(elevation: f32, azimuth: f32) -> Vec3 {
    let (sin, cos) = (math::libm::sinf, math::libm::cosf);
    Vec3::new(
        cos(elevation) * sin(azimuth),
        sin(elevation),
        -cos(elevation) * cos(azimuth),
    )
}

/// Places [`model_square`] facing up, `size` across, centered at `at`.
pub(crate) fn facing_up(size: f32, at: Vec3) -> Mat4 {
    let turned = Quat::from_rotation_x(-FRAC_PI_2);
    Mat4::from_scale_rotation_translation(Vec3::new(size, size, 1.0), turned, at)
}

/// A white 1-lux directional light along `direction`, shadowing `shadow_distance` ahead, if given.
pub(crate) fn sun(direction: Vec3, shadow_distance: Option<f32>) -> RenderLight {
    RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: direction.normalize(),
        color: Vec3::ONE,
        range: None,
        shadow_distance,
        size: 0.0,
    }
}

/// Orthographic, down from `at` onto a view `across` units square, its top toward -Z, seeing 1 to
/// `far` below.
pub(crate) fn looking_down(at: Vec3, across: f32, far: f32) -> Viewpoint {
    Viewpoint {
        position: at.as_dvec3(),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Orthographic {
            height: across,
            near: 1.0,
            far,
        },
    }
}

/// Draws of a gray square, settled in a view `side` pixels square, and the square's draw.
pub(crate) fn settled_square(
    renderer: &mut Renderer,
    stores: &mut Stores,
    side: u32,
) -> (Draws, MeshDraw) {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let mut draws = Draws::default();
    draws.push(square, flat, Mat4::IDENTITY, gray);
    settle(
        renderer,
        stores,
        filling([side; 2]),
        Viewpoint::default(),
        &draws,
    );
    (draws, MeshDraw::new(square, flat, gray))
}

/// Cuts `mesh`'s levels into meshlets like the cooker does, more simply.
///
/// Each meshlet has the sphere round its vertices' box, and a cone as
/// `meshopt_computeClusterBounds` makes it, widened for rounding.
pub(crate) fn cut_meshlets(mesh: &mut ModelMesh) {
    let positions = mesh.positions();
    let mut meshlets = Meshlets::default();
    for lod in &mesh.lods.levels {
        let start = lod.start as usize;
        let triangles = mesh.indices[start..start + lod.count as usize]
            .as_chunks::<3>()
            .0;
        let first = meshlets.meshlets.len() as u32;
        let mut rest = triangles;
        while !rest.is_empty() {
            let mut vertices: Vec<u32> = Vec::new();
            let mut taken = 0;
            for corners in rest {
                let new = corners.iter().filter(|c| !vertices.contains(c)).count();
                let full = vertices.len() + new > MAX_MESHLET_VERTICES as usize;
                if full || taken == MAX_MESHLET_TRIANGLES as usize {
                    break;
                }
                for &corner in corners {
                    if !vertices.contains(&corner) {
                        vertices.push(corner);
                    }
                }
                taken += 1;
            }
            let (cut, after) = rest.split_at(taken);
            rest = after;
            let at = |vertex: u32| positions[vertex as usize];
            let (low, high) = (vertices.iter())
                .fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(low, high), &v| {
                    (low.min(at(v)), high.max(at(v)))
                });
            let center = (low + high) / 2.0;
            let radius = vertices
                .iter()
                .map(|&v| at(v).distance(center))
                .fold(0.0, f32::max);
            let normals: Vec<Vec3> = (cut.iter())
                .map(|&[a, b, c]| (at(b) - at(a)).cross(at(c) - at(a)).normalize())
                .collect();
            let axis = normals.iter().sum::<Vec3>().normalize_or_zero();
            let least = normals.iter().map(|n| n.dot(axis)).fold(1.0, f32::min);
            let cone = if least <= 0.1 {
                [0, 0, 0, 127]
            } else {
                let cutoff = (1.0 - least * least).sqrt() + 0.03;
                let [x, y, z] = (axis * 127.0).round().to_array().map(|c| c as i8);
                [x, y, z, (cutoff * 127.0).ceil().min(127.0) as i8]
            };
            let place = |vertex: u32| vertices.iter().position(|&v| v == vertex).unwrap() as u8;
            meshlets.meshlets.push(Meshlet {
                vertices: meshlets.vertices.len() as u32,
                vertex_count: vertices.len() as u32,
                triangles: meshlets.triangles.len() as u32,
                triangle_count: cut.len() as u32,
                center,
                radius,
                cone,
            });
            meshlets.vertices.extend_from_slice(&vertices);
            meshlets
                .triangles
                .extend(cut.iter().flatten().map(|&corner| place(corner)));
            // Each meshlet's triangles from a word, as the cooker's are.
            let padded = meshlets.triangles.len().next_multiple_of(4);
            meshlets.triangles.resize(padded, 0);
        }
        meshlets
            .levels
            .push([first, meshlets.meshlets.len() as u32 - first]);
    }
    mesh.meshlets = meshlets;
}

/// The linear light of an sRGB-encoded channel, as a frame reads back.
pub(crate) fn decoded(channel: u8) -> f32 {
    math::srgb_to_linear(f32::from(channel) / 255.0)
}

/// The mean linear-light difference over every channel of frames `a` and `b`.
pub(crate) fn linear_distance(a: &[u8], b: &[u8]) -> f32 {
    assert_eq!(a.len(), b.len(), "frames of a size");
    let sum: f32 = (a.iter().zip(b))
        .map(|(&a, &b)| (decoded(a) - decoded(b)).abs())
        .sum();
    sum / a.len() as f32
}

/// What the view drew of `draws`, which comes back as the frame two later begins.
///
/// Renders the draws twice more, as they were.
pub(crate) fn drawn_again(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
) -> DrawCounts {
    for _ in 0..2 {
        render_without_ui(renderer, stores.data(viewport, viewpoint, draws));
    }
    renderer.drawn()
}

/// Renders a frame of `data`, without UI.
pub(crate) fn render_without_ui(renderer: &mut Renderer, data: RenderData<'_>) {
    assert!(
        renderer.render(data).expect("a frame"),
        "an offscreen image can always be rendered into"
    );
}

/// The `size` pixels at `origin` of a frame `width` pixels wide, rows of RGBA8, tightly packed.
pub(crate) fn region(frame: &[u8], width: u32, origin: [u32; 2], size: [u32; 2]) -> Vec<u8> {
    let row = |y: u32| {
        let start = ((origin[1] + y) * width + origin[0]) as usize * 4;
        &frame[start..start + size[0] as usize * 4]
    };
    (0..size[1]).flat_map(row).copied().collect()
}

/// The pixels of a headless renderer's last frame.
pub(crate) fn frame_pixels(renderer: &mut Renderer) -> Vec<u8> {
    (renderer.read_back())
        .expect("the frame's pixels")
        .expect("a headless renderer's frame can be read back")
}

/// The view a frame read back, as `renderer` gives it, if it read one.
pub(crate) fn view_read(renderer: &Renderer) -> Option<([u32; 2], Vec<u8>)> {
    let read = renderer.view_read().expect("a wait for the frame")?;
    let [width, height] = read.size();
    let mut pixels = vec![0; (width * height * 4) as usize];
    read.read_into(&mut pixels).expect("the view's pixels");
    Some((read.size(), pixels))
}

/// Compares `renderer`'s last frame with reference image `name`, shutting it down as [`shut_down`]
/// does.
pub(crate) fn check(mut renderer: Renderer, name: &str, width: u32, height: u32) {
    let pixels = renderer
        .read_back()
        .expect("the frame's pixels")
        .expect("a headless renderer's frame can be read back");
    shut_down(renderer);
    compare(name, width, height, &pixels);
}

/// Drops `renderer`, and checks that validation reported nothing.
pub(crate) fn shut_down(renderer: Renderer) {
    let validation = renderer.validation();
    drop(renderer);
    harness::check(&validation);
}

/// Compares RGBA8 `pixels` with reference image `name`, allowing for GPUs.
///
/// A pixel matches within 16 a channel, and 1 in 100 may not match. A mismatch writes
/// `<name>-<process ID>.actual.png` in `CARGO_TARGET_TMPDIR`.
pub(crate) fn compare(name: &str, width: u32, height: u32, pixels: &[u8]) {
    let count = width as usize * height as usize;
    assert_eq!(pixels.len(), count * 4, "{name}'s captured RGBA bytes");
    let reference = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/references")
        .join(format!("{name}.png"));
    if std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1") {
        write_png(&reference, width, height, pixels);
        println!("wrote {}", reference.display());
        return;
    }
    let (reference_size, expected) = read_png(&reference);
    assert_eq!(
        reference_size,
        [width, height],
        "{name}'s reference is a different size"
    );
    assert_eq!(expected.len(), count * 4, "{name}'s reference RGBA bytes");
    let mismatched = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected.as_chunks::<4>().0)
        .filter(|(got, want)| got.iter().zip(*want).any(|(&a, &b)| a.abs_diff(b) > 16))
        .count();
    let allowed = count / 100;
    if mismatched > allowed {
        let actual = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{name}-{}.actual.png", std::process::id()));
        write_png(&actual, width, height, pixels);
        panic!(
            "{mismatched} pixels differ from {name}'s reference, more than the {allowed} allowed; \
             the output is at {}",
            actual.display()
        );
    }
}

fn read_png(path: &Path) -> ([u32; 2], Vec<u8>) {
    let file = File::open(path).unwrap_or_else(|error| {
        panic!(
            "can't open {}: {error}; GG_UPDATE_REFERENCES=1 writes it",
            path.display()
        )
    });
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .expect("a PNG");
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .expect("a PNG's size fits in memory")
    ];
    let info = reader.next_frame(&mut pixels).expect("the PNG's pixels");
    assert_eq!(
        (info.color_type, info.bit_depth),
        (png::ColorType::Rgba, png::BitDepth::Eight),
        "references are 8-bit RGBA"
    );
    pixels.truncate(info.buffer_size());
    ([info.width, info.height], pixels)
}

pub(crate) fn write_png(path: &Path, width: u32, height: u32, pixels: &[u8]) {
    let file = File::create(path).expect("a file for the image");
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(pixels))
        .expect("the image written");
}
