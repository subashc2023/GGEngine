//! Turns the render data the engine hands it each frame into images, on `gg-gpu`.
//!
//! It knows nothing of the scene, ECS or gameplay. It takes plain data, so rendering can run on its
//! own thread, a frame behind the simulation.
//!
//! What it draws, in the game's view as its camera sees it:
//!
//! - Meshes, sprites, circles, panels, lines, grids and text, with games' shaders and textures and
//!   the engine's.
//! - Emitters' particles, born on the GPU into a pool of birth records. Only age carries a particle
//!   on from its record.
//! - Models, by glTF's metallic-roughness materials, with KHR_materials_ior's index and
//!   KHR_materials_specular's factor, or KHR_materials_pbrSpecularGlossiness's, under the frame's
//!   lights.
//! - A directional light's shadows, in cascades fitted to the view.
//! - A sky behind it all, an image or an atmosphere made from its sun, prefiltered on the GPU. The
//!   atmosphere hazes what's far.
//! - Ambient occlusion from the view's depth, and reflections traced through that depth, in place
//!   of specular light.
//! - Bounce light: probes round what the view shows nearest that trace the view's models, whose
//!   light lights shade from all around in place of the sky's.
//! - Opaque and masked meshes by their meshlets, shaded from a visibility buffer.
//! - Paths traced through the view's models in place of the view's light, as Cycles renders it:
//!   through ray queries, by a Mac's own hardware, or through the renderer's own hierarchies.
//! - Height fog, and a game's UI in the view's space.
//! - With the `egui` feature, egui's UI over the view and in windows of its own.
//!
//! The view is drawn in HDR, its exposure adapting to the light it meters. It's antialiased against
//! the frames before it or by SMAA, blurred by depth of field and motion, bloomed, graded, put
//! through a lens's vignette, chromatic aberration and grain, and tonemapped for an SDR or HDR
//! display. A menu can have it all out of focus behind it.
//!
//! Picks read back the ID of the draw at a pixel. An outline rings what the view shows of a set of
//! IDs. Each frame's passes are a render graph, which places their barriers and makes the view's
//! images and the shadow maps.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

// For the code `#[derive(ShaderData)]` writes, which names `::gg_engine`, as games have only that.
extern crate self as gg_engine;

mod ahead;
mod ao;
mod atmosphere;
mod behind;
mod bloom;
mod bounce_light;
mod circle;
mod cloth;
mod cluster;
/// The codes of gg-renderer's errors and log events.
pub mod codes;
mod color_grading;
mod data;
mod depth_of_field;
mod display;
mod draws;
mod dynamic_scale;
// Without `egui`, `none.rs` holds a UI's pass that draws none.
#[cfg(feature = "egui")]
mod egui_frame;
#[cfg(not(feature = "egui"))]
#[path = "egui_frame/none.rs"]
mod egui_frame;
mod exposure;
mod fog;
mod frame;
mod ggx_coat;
mod ggx_glass;
mod ggx_layers;
mod ggx_ltc;
mod grid;
mod kept_sprites;
mod kept_view;
mod lamps;
mod lens;
mod light;
mod line;
mod mesh;
mod model;
mod motion_blur;
mod near;
mod packed;
mod packed_sheets;
mod panel;
mod parallel;
mod particles;
mod passes;
mod pick;
mod pipelines;
mod reflections;
mod shader;
mod shadow;
mod skin;
mod sky;
mod smaa;
mod sprite;
mod taa;
mod text;
mod texture;
mod tonemap;
mod trace;
mod traced;
mod upscale;
mod view;
mod view_blur;
mod view_mode;
mod viewpoint;
mod vulkan;

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use gg_core::math::DVec3;
use gg_core::{Error, Result};
use gg_gpu::{
    ColorImage, ColorSpace, Device, Format, Frames, Graph, Instance, PassId, Surface, Swapchain,
    Texture as GpuTexture,
};
use tracing::info;

// For the code `#[derive(ShaderData)]` writes.
#[doc(hidden)]
pub use bytemuck::NoUninit;

pub use ao::AmbientOcclusion;
pub use atmosphere::Atmosphere;
pub use bounce_light::BounceLight;
pub use circle::Circle;
pub use color_grading::ColorGrading;
pub use data::{
    DEFAULT_STAND_IN_AFTER, DEFAULT_UPLOAD_BUDGET, DrawCounts, Pixels, RenderData, Settings,
    Streaming, Tracing, Uploads, Viewport,
};
pub use depth_of_field::{DepthOfField, TiltShift};
pub use display::{ColorVision, DisplayOutput, Hdr, Tells};
pub use draws::{Draws, DrawsMark, MAX_DRAWS, MAX_JOINTS, MAX_PARAM_BYTES, Room, SpriteSlots};
#[cfg(feature = "egui")]
pub use egui_frame::{EguiFrame, ViewCallback};
pub use exposure::{AutoExposure, light_scale};
pub use fog::Fog;
/// The codes of gg-gpu's errors and log events, which the renderer passes up, for the crates above
/// it that can't name gg-gpu.
pub use gg_gpu::codes as gpu_codes;
pub use gg_gpu::{
    Arenas, Blend, DisplayLight, GpuChoice, ImageKind, ImageRead, MAX_TEXTURE_SIZE, MemoryBudget,
    QUICK_LOADS, Sampler, UploadPath, Validation, Window, Wrap, mip_sizes,
};
pub use grid::{Grid, GridLines};
pub use kept_sprites::{KeptSprite, KeptSprites, MAX_KEPT_SPRITES, Pose};
pub use lamps::LampShadows;
pub use lens::Lens;
pub use light::{RenderLight, RenderLightKind};
pub use line::Line;
pub use mesh::{Lod, Lods, MAX_LEVELS, Mesh, MeshDraw, Meshes, Scene};
#[doc(hidden)]
pub use model::Params as ModelParams;
pub use model::{
    AlphaMode, BadDraw, Clearcoat, Material, MaterialId, Materials, ModelVertex, Sampled, Sheen,
    Translucency, Volume, Workflow,
};
pub use motion_blur::MotionBlur;
pub use packed::{
    MAX_MESHLET_TRIANGLES, MAX_MESHLET_VERTICES, Meshlet, Meshlets, ModelMesh, PackedVertex,
    Packing, SkinVertex,
};
pub use packed_sheets::{PackedSheet, PackedSheets};
pub use panel::Panel;
pub use particles::{Births, Bursts, Emission, EmitterShape, MAX_PARTICLES, Particles};
pub use pick::{MAX_PICKS, PixelPick};
pub use reflections::Reflections;
pub use shader::{
    Compiled, DataField, DataLayout, Shader, ShaderData, ShaderSource, Shaders, compile_shader,
    files_slangc_named,
};
pub use shadow::{ShadowDrawn, ShadowMoved, ShadowQuality};
pub use sky::{SkyImage, SkySunData, find_sky_sun};
pub use sprite::{CutBefore, Sprite, SpriteSheet};
pub use taa::Antialiasing;
pub use text::Glyph;
pub use texture::{Map, Mipmaps, Texels, Texture, Textures};
#[doc(hidden)]
pub use texture::{
    add_levels, add_map_mipmaps, add_mask_mipmaps, clear_rims, downsample_mask, normal_spread,
    normal_spread_size, paired_level, widen_by_normals, widen_roughness,
};
pub use tonemap::Tonemapper;
pub use trace::TRACED_BOUNCES;
pub use upscale::MIN_RENDER_SCALE;
pub use view::{ImagePlacement, Outline};
pub use view_mode::{Channel, FrameImage, ViewMode};
pub use viewpoint::{Projection, Viewpoint};
pub use vulkan::Vulkan;

use ahead::Ahead;
use dynamic_scale::DynamicScale;
use exposure::Adapting;
use frame::Carried;
use kept_view::KeptView;
use passes::Passes;
use pick::Picks;
use sky::SkySun;

/// A headless renderer's image's debug name.
const OFFSCREEN: &str = "offscreen color";

/// `id` as the view's IDs hold it, low half first: shaders have no 64-bit integers.
fn halves(id: u64) -> [u32; 2] {
    [id as u32, (id >> 32) as u32]
}

/// Renders frames into a window or an offscreen image, and egui's UI into the app's other windows.
pub struct Renderer {
    frames: Box<Frames>,
    output: Output,
    /// The last frame's [`RenderData::origin`]. What's kept across frames is relative to it.
    origin: DVec3,
    /// The other windows' keys, in `windows`' order.
    window_keys: Vec<u64>,
    windows: Vec<Swapchain>,
    passes: Box<Passes>,
    /// The last image name the frame couldn't find and warned of.
    missing: Option<String>,
    /// The paths a pixel took in the last frame, if it traced.
    traced: Option<u32>,
    /// Whether views may show paths traced ([`Tracing`]).
    traces: bool,
    /// Whether frames asking to trace of a renderer that traces nothing were warned of.
    untraced_warned: bool,
    /// Whether frames may take bounce light ([`Settings::bounce_light`]), and whether frames asking
    /// for it of a renderer that may not were warned of.
    bounces: bool,
    unbounced_warned: bool,
    /// Whether a frame asking for ray-traced reflections without a traced scene was warned of.
    warned_no_rt: bool,
    /// Whether the last frame took bounce light whose probes settle still
    /// ([`Renderer::bounce_light_settling`]).
    bounce_settling: bool,
    /// Whether nobody sees the view ([`Renderer::hide_view`]).
    view_hidden: bool,
    /// Whether more is to stream than the queue holds ([`Renderer::expect_assets`]).
    assets_expected: bool,
    /// What [`Renderer::images`] gives.
    images: Vec<FrameImage>,
    /// Tracks which image sky showing has reported its sun.
    sky_sun: SkySun,
    /// The images frames carry from one to the next, kept apart from their passes.
    carried: Box<Carried>,
    /// Declared afresh each frame, in the last frame's memory.
    graph: Graph,
    /// The UI passes into the other windows, in order.
    window_passes: Vec<PassId>,
    /// The texture the view's pixels go into while it shows [`RenderData::pixels`], and whether a
    /// frame has written it.
    pixels: Option<(GpuTexture, bool)>,
    view_read: frame::ViewRead,
    /// Whether frames read the view's light back ([`Renderer::read_light`]), and the last frame's
    /// number if it did, else 0.
    read_light: bool,
    light_read: u64,
    /// Whether paths traced take rough glass's refraction unchecked, as Cycles evaluates it
    /// ([`Renderer::trace_glass_as_cycles`]).
    glass_as_cycles: bool,
    /// What paths traced layer coats by as Cycles does ([`Renderer::trace_layers_as_cycles`]).
    cycles_layers: Option<ggx_layers::CyclesLayers>,
    /// Whether what's inside a light's sphere is lit by it, and smooth thin glass shows the sphere, as
    /// in Cycles ([`Renderer::trace_lights_as_cycles`]).
    lights_as_cycles: bool,
    /// From asked to answered.
    picks: Picks,
    instance: Arc<Instance>,
    device: Arc<Device>,
    vsync: bool,
    /// From [`Settings::visibility_buffer`].
    visibility_buffer: bool,
    /// From [`Settings::gathers_light`].
    gathers_light: bool,
    /// From [`Settings::half_size_occlusion`].
    half_size_occlusion: Option<bool>,
    /// From [`Settings::reflection_rays`].
    reflection_rays: Option<u32>,
    /// From [`Settings::capture`].
    capture: Option<NonZeroU64>,
    /// Set once rendering fails. A failure can leave the GPU's copies of meshes and textures
    /// unfinished.
    failed: bool,
    /// From [`Settings::most_skipped`].
    most_skipped: Option<u32>,
    /// The frames skipped for want of GPU memory since the last that began.
    skips: u32,
    /// What [`Renderer::waited`] gives.
    waited: Duration,
    /// What [`Renderer::drawn`] gives.
    drawn: DrawCounts,
    /// Whether frames' draws past their caps were warned of.
    capped: draws::Capped,
    /// Per frame in flight, by number: what it drew of the draws it didn't cull, and whether it
    /// culled any. The frame two later adds the culling's counts as they come back.
    counted: [(u64, DrawCounts, bool); 2],
    /// The game's view's exposure and a tool's look's, adapted apart
    /// ([`RenderData::from_viewport`]).
    adapting: [Adapting; 2],
    /// What lit shading multiplied light by in the last frame, 0 before the first.
    exposed: f32,
    kept_view: KeptView,
    dynamic_scale: DynamicScale,
    /// Makes pipelines that frames may need later.
    ahead: Ahead,
}

enum Output {
    Window(Box<Swapchain>),
    /// The image, and the size and color space it's to have. The next frame remakes the image if
    /// they differ.
    Offscreen(ColorImage, [u32; 2], ColorSpace),
}

impl Output {
    /// The format frames render into it in.
    fn format(&self) -> Format {
        match self {
            Self::Window(swapchain) => swapchain.format(),
            Self::Offscreen(image, ..) => image.format(),
        }
    }
}

// The renderer and its uploads move to the engine's render thread.
const _: () = {
    const fn send<T: Send>() {}
    send::<Renderer>();
    send::<Uploads>();
    // Keep `Renderer` small on the stack so Windows' 1 MiB debug main thread stack never overflows
    // when callers construct, move, or hold multiple renderers.
    assert!(size_of::<Renderer>() <= 4096);
};

impl Renderer {
    /// A renderer on `vulkan`, loaded for windows, presenting to `window`, of `width` by `height`
    /// drawable pixels.
    pub fn windowed(
        vulkan: Vulkan,
        settings: &Settings<'_>,
        window: Arc<dyn Window>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let _zone = gg_core::zone!();
        let instance = vulkan.loaded()?;
        let surface = Surface::new(&instance, window, "main window")?;
        let device = Device::new(
            &instance,
            settings.gpu,
            Some(&surface),
            settings.uploads,
            settings.mesh_shaders,
            settings.ray_query(),
            settings.micromaps,
        )?;
        let swapchain = Swapchain::new(&device, surface, width, height, settings.vsync)?;
        Self::new(
            &instance,
            &device,
            Output::Window(Box::new(swapchain)),
            settings,
        )
    }

    /// A renderer on `vulkan` into an offscreen image of `width` by `height` pixels.
    ///
    /// # Panics
    ///
    /// - If a side is 0.
    pub fn headless(
        vulkan: Vulkan,
        settings: &Settings<'_>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let _zone = gg_core::zone!();
        Self::headless_on(&vulkan.loaded()?, settings, width, height)
    }

    /// [`Renderer::headless`] on `instance`. For the GPU tests, which share one.
    ///
    /// # Panics
    ///
    /// - If a side is 0.
    #[doc(hidden)]
    pub fn headless_on(
        instance: &Arc<Instance>,
        settings: &Settings<'_>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let device = Device::new(
            instance,
            settings.gpu,
            None,
            settings.uploads,
            settings.mesh_shaders,
            settings.ray_query(),
            settings.micromaps,
        )?;
        let image = ColorImage::new(&device, width, height, OFFSCREEN)?;
        let output = Output::Offscreen(image, [width, height], ColorSpace::Srgb);
        Self::new(instance, &device, output, settings)
    }

    fn new(
        instance: &Arc<Instance>,
        device: &Arc<Device>,
        output: Output,
        settings: &Settings<'_>,
    ) -> Result<Self> {
        if let Some(frame) = settings.capture
            && !device.can_capture()
        {
            let message = format!(
                "frame {frame} is to be captured, but RenderDoc's layer isn't active on device \
                 {:?}; run the app through `renderdoccmd capture`",
                device.name()
            );
            return Err(Error::new(codes::RENDERER_NO_RENDERDOC, message));
        }
        // The cache loads before the passes make their pipelines.
        if let Some(data) = settings.pipeline_cache {
            device.load_pipeline_cache(data, settings.pipeline_cache_file)?;
        }
        let mut frames = Box::new(Frames::new(device)?);
        frames.time_stages(settings.watched);
        if settings.watched {
            frames.mark_passes()?;
        }
        let passes = Passes::new(device, output.format(), settings)?;
        Ok(Self {
            frames,
            output,
            origin: DVec3::ZERO,
            window_keys: Vec::new(),
            windows: Vec::new(),
            passes,
            missing: None,
            traced: None,
            traces: settings.tracing != Tracing::Off,
            untraced_warned: false,
            bounces: settings.bounce_light,
            unbounced_warned: false,
            warned_no_rt: false,
            bounce_settling: false,
            view_hidden: false,
            assets_expected: false,
            images: Vec::new(),
            sky_sun: SkySun::default(),
            carried: Box::default(),
            graph: Graph::default(),
            window_passes: Vec::new(),
            pixels: None,
            view_read: frame::ViewRead::default(),
            read_light: false,
            glass_as_cycles: false,
            cycles_layers: None,
            lights_as_cycles: false,
            light_read: 0,
            picks: Picks::default(),
            instance: instance.clone(),
            device: device.clone(),
            vsync: settings.vsync,
            visibility_buffer: settings.visibility_buffer,
            gathers_light: settings.gathers_light,
            half_size_occlusion: settings.half_size_occlusion,
            reflection_rays: settings.reflection_rays,
            capture: settings.capture,
            failed: false,
            most_skipped: settings.most_skipped,
            skips: 0,
            waited: Duration::ZERO,
            drawn: DrawCounts::default(),
            capped: draws::Capped::default(),
            counted: [(0, DrawCounts::default(), false); 2],
            adapting: [Adapting::default(), Adapting::default()],
            exposed: 0.0,
            kept_view: KeptView::default(),
            dynamic_scale: DynamicScale::default(),
            ahead: Ahead::default(),
        })
    }

    /// Tells the renderer the window's drawable area changed size. Headless, the next frame renders
    /// into an offscreen image of that size.
    ///
    /// # Panics
    ///
    /// - Headless, if a side is 0.
    pub fn resize(&mut self, width: u32, height: u32) {
        match &mut self.output {
            Output::Window(swapchain) => swapchain.resize(width, height),
            Output::Offscreen(_, size, _) => {
                assert!(width > 0 && height > 0, "an offscreen image has an area");
                *size = [width, height];
            }
        }
    }

    /// Starts presenting to another of the app's windows, named `key` in
    /// [`Renderer::render_with_ui`], of `width` by `height` drawable pixels. Its Vulkan objects are
    /// named after `title`. A headless renderer can't start presenting, because its GPU was opened
    /// without a window.
    ///
    /// # Panics
    ///
    /// - If window `key` is already open.
    #[cfg(feature = "egui")]
    pub fn open_window(
        &mut self,
        key: u64,
        window: Arc<dyn Window>,
        title: &str,
        width: u32,
        height: u32,
    ) -> Result<()> {
        assert!(
            !self.window_keys.contains(&key),
            "window {key} is already open"
        );
        let surface = Surface::new(&self.instance, window, title)?;
        let mut swapchain = Swapchain::new(&self.device, surface, width, height, self.vsync)?;
        swapchain.set_visible(true);
        self.window_keys.push(key);
        self.windows.push(swapchain);
        Ok(())
    }

    /// Stops presenting to window `key`, if it's open, once the GPU is done with it.
    #[cfg(feature = "egui")]
    pub fn close_window(&mut self, key: u64) {
        if let Some(i) = self.window_keys.iter().position(|&open| open == key) {
            self.window_keys.swap_remove(i);
            self.windows.swap_remove(i);
        }
    }

    /// Tells the renderer that window `key`'s drawable area changed size.
    #[cfg(feature = "egui")]
    pub fn resize_window(&mut self, key: u64, width: u32, height: u32) {
        if let Some(i) = self.window_keys.iter().position(|&open| open == key) {
            self.windows[i].resize(width, height);
        }
    }

    /// Sets whether window `key`'s contents can be seen. One wholly covered gets no frames, because
    /// taking an image for it can hold up every window's.
    #[cfg(feature = "egui")]
    pub fn set_window_visible(&mut self, key: u64, visible: bool) {
        if let Some(i) = self.window_keys.iter().position(|&open| open == key) {
            self.windows[i].set_visible(visible);
        }
    }

    /// Whether windows present at the display's refresh rate ([`Renderer::set_vsync`]).
    pub fn vsync(&self) -> bool {
        self.vsync
    }

    /// Has later frames stream at most `bytes` each of meshes and textures, in place of
    /// [`Settings::upload_budget`].
    pub fn set_upload_budget(&mut self, bytes: u64) {
        self.passes.meshes.set_streamed_budget(bytes);
    }

    /// Says whether nobody sees the view of later frames, as under a picture darkened for a scene to
    /// load.
    ///
    /// Such frames trace no reflections while anything streams or bounce light settles.
    pub fn hide_view(&mut self, hidden: bool) {
        self.view_hidden = hidden;
    }

    /// Says whether textures or meshes that later frames show are still to come, in no frame's uploads
    /// yet, as while threads decode images.
    ///
    /// After a cut to a scene that still loads, bounce light starts over once all has streamed, so it
    /// waits for these too.
    pub fn expect_assets(&mut self, expected: bool) {
        self.assets_expected = expected;
    }

    /// Sets whether every window presents at the display's refresh rate, from the next frame.
    ///
    /// With `vsync`, windows present at the refresh rate. Without it, they present as fast as
    /// frames render, as [`Settings::vsync`] says. Headless, it does nothing.
    pub fn set_vsync(&mut self, vsync: bool) {
        self.vsync = vsync;
        if let Output::Window(swapchain) = &mut self.output {
            swapchain.set_vsync(vsync);
        }
        for window in &mut self.windows {
            window.set_vsync(vsync);
        }
    }

    /// Sets whether the main window is shown on screen.
    ///
    /// A shown window bounds paced display waits by a deadline so a wedged display does not hang
    /// the run. Headless, it does nothing.
    pub fn set_visible(&mut self, visible: bool) {
        if let Output::Window(swapchain) = &mut self.output {
            swapchain.set_visible(visible);
        }
    }

    /// Shared atomic visibility flag for the main window's swapchain, or `None` headless.
    ///
    /// Updating this from the window event thread immediately pauses or resumes any in-flight
    /// paced display wait on the render thread without waiting for frame hand-off.
    pub fn visibility(&self) -> Option<Arc<AtomicBool>> {
        match &self.output {
            Output::Window(swapchain) => Some(swapchain.visibility()),
            Output::Offscreen(..) => None,
        }
    }

    /// Whether the main window presents at the display's refresh rate whatever's asked, because the
    /// driver offers nothing else. False headless.
    pub fn vsync_forced(&self) -> bool {
        match &self.output {
            Output::Window(swapchain) => swapchain.vsync_forced(),
            Output::Offscreen(..) => false,
        }
    }

    /// Whether the main window's display takes HDR ([`RenderData::display`]), as of the last
    /// [`Renderer::check_display`]. False headless.
    pub fn hdr_supported(&self) -> bool {
        match &self.output {
            Output::Window(swapchain) => swapchain.hdr_supported(),
            Output::Offscreen(..) => false,
        }
    }

    /// Asks again whether the main window's display takes HDR.
    ///
    /// Call it as the window may have come to another display, or the player may have changed the
    /// display's settings. On macOS, call it on the main thread, which alone can ask. Headless, it
    /// does nothing.
    pub fn check_display(&mut self) {
        if let Output::Window(swapchain) = &mut self.output {
            swapchain.check_display();
        }
    }

    /// Reads what the main window's display shows now, where the OS says and it changes as the
    /// player sets the screen ([`display_peak`](Self::display_peak)). It asks all of
    /// [`check_display`](Self::check_display) once the display begins or stops showing HDR.
    ///
    /// Call it every frame, on macOS on the main thread. It allocates nothing. Headless, and where
    /// the OS says nothing, it does nothing.
    pub fn watch_display(&mut self) {
        if let Output::Window(swapchain) = &mut self.output {
            swapchain.watch_display();
        }
    }

    /// The brightest light the main window's display shows now, in nits as [`Hdr`] counts them,
    /// as of the last [`watch_display`](Self::watch_display). `None` where the OS doesn't say, and
    /// headless.
    ///
    /// Only macOS says. HDR frames there roll off to it, whatever [`Hdr::peak`] is. It changes
    /// with the screen's brightness.
    pub fn display_peak(&self) -> Option<f32> {
        match &self.output {
            Output::Window(swapchain) => Some(swapchain.headroom()? * ColorSpace::SCRGB_ONE),
            Output::Offscreen(..) => None,
        }
    }

    /// What the OS says of the light of the main window's display, as of the last
    /// [`check_display`](Self::check_display). Only Windows says: nothing headless.
    ///
    /// Unlike [`display_peak`](Self::display_peak), it changes nothing the frames show, except what
    /// the display is told as [`Hdr::tells`] asks.
    pub fn display_light(&self) -> DisplayLight {
        match &self.output {
            Output::Window(swapchain) => swapchain.display_light(),
            Output::Offscreen(..) => DisplayLight::default(),
        }
    }

    /// Has a headless renderer's later frames be in `color_space`, as an HDR window's would. For
    /// the GPU tests.
    #[doc(hidden)]
    pub fn set_offscreen_color_space(&mut self, color_space: ColorSpace) {
        if let Output::Offscreen(_, _, space) = &mut self.output {
            *space = color_space;
        }
    }

    /// Renders a frame from `data` and presents it.
    ///
    /// It reads `data.picks`, unless `data.read_picks` is false, and answers picks as [`PixelPick`]
    /// says. Then it outlines what `data.outline` says from this frame's IDs.
    ///
    /// Returns `false` when there was nothing to render into, such as when the window is minimized.
    /// It does so too when GPU memory has no room for the frame's buffers. The meshes and textures
    /// then stay in `data.uploads`, and the picks wait for the next frame that renders.
    ///
    /// The frame finds memory for what the world can grow before it acquires an image. That is its
    /// graph's buffers and images, the scene's table, and room for its uploads. A frame that
    /// memory has no room for is skipped, and the window keeps its last image. Each run of skipped
    /// frames warns `renderer.frame_skipped` once. A skipped frame pauses 16 ms before it returns,
    /// because no display paces a frame that presents nothing. [`Settings::most_skipped`] limits
    /// the run.
    ///
    /// Streaming:
    ///
    /// - The frame streams the queued meshes and textures to the GPU in order, within
    ///   [`Settings::upload_budget`] or [`Renderer::set_upload_budget`]. `data.uploads`' assets queue
    ///   after those from before. The texture of `data.sky` goes before them all.
    /// - Each asset draws from the first frame it's all there on. Until then a mesh draws nothing,
    ///   and a texture samples as a white pixel, or zeros if its texels are data (text then draws
    ///   nothing). An asset replaced draws as before until its replacement is there.
    /// - Through a transfer queue, no frame waits for the copies. What a frame streams draws in a
    ///   later frame. [`Renderer::streaming`] tells what's still on the way.
    /// - An asset that would take GPU memory past its budget waits, and warns
    ///   `renderer.over_budget` once. The assets after it go on. When nothing else is being copied,
    ///   it goes ahead on its own, so a game comes up on a GPU already past its budget.
    /// - An asset whose buffers or image don't fit in GPU memory warns `renderer.out_of_memory`
    ///   once and waits. It's retried as room comes.
    /// - A mesh whose buffer would pass the device's `maxBufferSize` or `maxMemoryAllocationSize`
    ///   never draws. It warns `renderer.mesh_too_large` and leaves the queue.
    /// - A mesh, texture or shader removed draws nothing, or samples as its stand-in, from the
    ///   frame that takes the removal on. An asset replaced while it streams drops that stream for
    ///   its replacement's.
    ///
    /// [`Settings::capture`]'s frame is captured through RenderDoc, which logs `Frame captured`
    /// with the capture's path. If that frame has nothing to render into, the next that renders is
    /// captured.
    ///
    /// # Errors
    ///
    /// - Any error ends the renderer, which can then only be dropped. A failed frame can leave the
    ///   GPU's copies of meshes and textures unfinished, so every later call fails with
    ///   `renderer.failed`.
    /// - `gpu.out_of_memory` for a frame that memory has no room for, after
    ///   [`Settings::most_skipped`] skipped in a row. Until then, a skipped frame is no error.
    /// - A capture that fails to start, such as while another is under way (`gpu.capture_busy`),
    ///   or that RenderDoc doesn't make (`gpu.capture_failed`). It leaves the renderer as it was.
    ///
    /// A replaced shader whose new pipeline can't be made is no error: it warns, and the shader
    /// draws as before.
    ///
    /// A frame asking past one of the renderer's caps draws up to it, and warns
    /// `renderer.too_many_draws` once a run for each. The caps keep each buffer a frame makes
    /// within the device's limits:
    ///
    /// - [`MAX_DRAWS`] draws and [`MAX_PARAM_BYTES`] of their parameters in each of `data.draws`
    ///   and `data.canvas`, and [`MAX_JOINTS`] joints.
    /// - 2^21 scene slots ([`Scene::set`]).
    /// - 2^19 culled instances, and 68 MiB of their transforms, IDs and parameters a view.
    /// - 512 MiB of skinned vertices, and as much of their hierarchies where rays walk.
    /// - 4,096 lights. Past it, the frame keeps the shadows' caster, then directional lights, then
    ///   those nearest the view.
    ///
    /// # Panics
    ///
    /// - If `data.uploads` holds meshes, shaders or textures taken from another [`Meshes`],
    ///   [`Shaders`] or [`Textures`] than before. Mixing them could draw a mesh with a shader of
    ///   another vertex or parameter type.
    /// - If `data.draws` draws a mesh, or with a shader, whose handle no upload has brought yet.
    /// - If its viewpoint's projection can't project, as [`Projection`] says.
    /// - If it asks more than [`MAX_PICKS`] picks.
    pub fn render(&mut self, data: RenderData<'_>) -> Result<bool> {
        self.render_any(data, None, &mut [], None)
    }

    /// Like [`Renderer::render`], with `ui` over the frame. It also draws each other window's UI
    /// from `windows` over black, and presents them all.
    ///
    /// `windows` is in the order egui ran their passes, before `ui`'s: the order of their texture
    /// changes. A window not open, or with no swapchain image free yet, is left as it was. A frame
    /// with nothing to render into leaves the texture changes to the next that renders.
    #[cfg(feature = "egui")]
    pub fn render_with_ui(
        &mut self,
        data: RenderData<'_>,
        ui: EguiFrame<'_>,
        windows: &mut [(u64, EguiFrame<'_>)],
    ) -> Result<bool> {
        self.render_any(data, Some(ui), windows, None)
    }

    /// Like [`Self::render_with_ui`], reading `pick` from this frame only.
    ///
    /// The pick goes first even if `data.read_picks` leaves ordinary picks for the next frame.
    /// A frame with nothing to render into discards it. Otherwise [`Self::picked`] answers it
    /// like any [`PixelPick`].
    #[cfg(feature = "egui")]
    pub fn render_with_ui_and_pick(
        &mut self,
        data: RenderData<'_>,
        ui: EguiFrame<'_>,
        windows: &mut [(u64, EguiFrame<'_>)],
        pick: PixelPick,
    ) -> Result<bool> {
        self.render_with_ui_and_probe(data, ui, windows, Some(pick), None)
    }

    /// Like [`Self::render_with_ui`], with a one-frame pick or a single pixel to read back.
    ///
    /// `pick` works as in [`Self::render_with_ui_and_pick`]. With `pixel` and `data.read_view`,
    /// [`Self::view_read`] gives a 1×1 image at that column and row from the view's top left.
    ///
    /// # Panics
    ///
    /// - As [`Self::render`] does.
    /// - The pixel to read lies outside the view.
    #[cfg(feature = "egui")]
    pub fn render_with_ui_and_probe(
        &mut self,
        mut data: RenderData<'_>,
        ui: EguiFrame<'_>,
        windows: &mut [(u64, EguiFrame<'_>)],
        pick: Option<PixelPick>,
        pixel: Option<[u32; 2]>,
    ) -> Result<bool> {
        self.picks.probe = pick.map(|pick| (pick, data.read_picks));
        data.read_picks |= pick.is_some();
        let rendered = self.render_any(data, Some(ui), windows, pixel);
        self.picks.probe = None;
        rendered
    }

    /// The body of [`Renderer::render`], and of `render_with_ui`, which gives a UI.
    fn render_any(
        &mut self,
        data: RenderData<'_>,
        ui: Option<egui_frame::EguiFrame<'_>>,
        windows: &mut [(u64, egui_frame::EguiFrame<'_>)],
        pixel: Option<[u32; 2]>,
    ) -> Result<bool> {
        self.waited = Duration::ZERO;
        self.drawn = DrawCounts::default();
        self.view_read = frame::ViewRead { frame: 0, pixel };
        self.light_read = 0;
        self.picks.ask(data.picks);
        if self.failed {
            return Err(Error::new(
                codes::RENDERER_FAILED,
                "a frame failed before, which can leave meshes and textures unfinished on the \
                 GPU; the renderer can only be dropped",
            ));
        }
        // The frame about to begin. One with nothing to render into begins none.
        let frame = self.frames.submitted() + 1;
        // Another handle on the device, so the capture doesn't borrow the renderer.
        let device =
            (self.capture.map(NonZeroU64::get) == Some(frame)).then(|| self.device.clone());
        let capture = device.as_deref().map(Device::start_capture).transpose()?;
        let rendered = self.render_frame(data, ui, windows);
        self.failed = rendered.is_err();
        // A frame that fails or renders nothing discards the capture when the capture drops.
        let rendered = rendered?;
        if rendered && let Some(capture) = capture {
            let path = capture.end()?;
            info!(frame, path = %path.display(), "Frame captured");
        }
        Ok(rendered)
    }

    /// How long the last [`Renderer::render`] waited for the GPU to finish an earlier frame and for
    /// the display to free an image. Zero if it rendered no frame.
    pub fn waited(&self) -> Duration {
        self.waited
    }

    /// Waits until the next frame can render without a wait: until the GPU has finished with what
    /// the frame will use, and the main window's display has let go of an image for it.
    ///
    /// Returns when the GPU finished, if this waited for it.
    ///
    /// # Errors
    ///
    /// - The GPU or the display hangs past its deadline, or the device is lost.
    pub fn await_next(&mut self) -> Result<Option<Instant>> {
        self.frames.await_next(match &mut self.output {
            Output::Window(swapchain) => Some(swapchain),
            Output::Offscreen(..) => None,
        })
    }

    /// What the GPU drew in the game's view two frames before the last [`Renderer::render`] that
    /// rendered one, as its opaque runs' culling counted on the GPU.
    ///
    /// Zero if the last call rendered no frame, before then, and for a frame without the view or
    /// whose view had no area. A frame that kept the view ([`RenderData::view_blur`]) counts its
    /// canvas alone. Not counted: the UI's draws, and draws of meshes not yet drawable or
    /// removed, or with shaders removed.
    pub fn drawn(&self) -> DrawCounts {
        self.drawn
    }

    /// The GPU time of the frame two before the last [`Renderer::render`] that rendered one, as
    /// [`Frames::gpu_time`](gg_gpu::Frames::gpu_time) says.
    ///
    /// `None` before then, and when the graphics queue writes no timestamps. With gg-core's `tracy`
    /// feature, Tracy's GPU timeline shows each pass.
    pub fn gpu_time(&self) -> Option<Duration> {
        self.frames.gpu_time()
    }

    /// The GPU time of each stage of the frame [`Renderer::gpu_time`] gives, in order, as
    /// [`Frames::stage_times`](gg_gpu::Frames::stage_times) says. Empty unless the renderer is
    /// [watched](Settings::watched).
    pub fn stage_times(&self) -> &[(&'static str, Duration)] {
        self.frames.stage_times()
    }

    /// What lit shading multiplied light by in the last frame: [`RenderData::exposure`], or what
    /// [`RenderData::auto_exposure`] adapted it to. 0 before the first.
    pub fn exposure(&self) -> f32 {
        self.exposed
    }

    /// The exposure value the game's view's [`RenderData::auto_exposure`] last adapted to, before
    /// its compensation. `None` while it doesn't adapt.
    pub fn adapted(&self) -> Option<f32> {
        self.adapting[0].adapted()
    }

    /// Has the game's view's [`RenderData::auto_exposure`] adapt anew from exposure value
    /// `adapted`, in place of [`RenderData::exposure`]'s, as [`Renderer::adapted`] gave it.
    ///
    /// A run restored from another's snapshot shows its first frames at that run's exposure, not
    /// at the environment's until the first metering.
    pub fn adapt_from(&mut self, adapted: f32) {
        self.adapting[0].adapt_from(adapted);
    }

    /// What the last frame that cast shadows drew of each shadow map of what holds still: the
    /// cascades', nearest first, then the one past their reach. `None` before any, and once a frame
    /// renders the view without shadows.
    ///
    /// A renderer keeps the maps from frame to frame, and draws only the tiles of each that the
    /// view needs and the map doesn't hold.
    pub fn shadows_drawn(&self) -> Option<[ShadowDrawn; 5]> {
        self.carried.shadows.drawn()
    }

    /// What that frame did with each cascade's shadow map of what moves, nearest first. A
    /// cascade's is `None` where nothing moves over it: its shadows are read from its map of what
    /// holds still.
    ///
    /// What moves is drawn over a copy of the tiles under it, so it costs no draw of what holds
    /// still.
    pub fn shadows_moved(&self) -> Option<[Option<ShadowMoved>; 4]> {
        self.carried.shadows.moved()
    }

    /// What the last frame submitted did with its point and spot lights' shadow maps.
    pub fn lamp_shadows(&self) -> LampShadows {
        self.carried.lamps.did()
    }

    /// The GPU memory, in bytes, of the frames' own images, the view's among them. Images whose
    /// uses in a frame don't overlap share it.
    pub fn transient_bytes(&self) -> u64 {
        self.frames.transient_bytes()
    }

    /// What's still streaming after the last [`Renderer::render`]. Empty once every mesh and
    /// texture added is drawable or removed, and that render drew everything by its own shader. A
    /// test renders until then.
    pub fn streaming(&self) -> Streaming {
        Streaming {
            pipelines: self.passes.meshes.asked(),
            ..self.passes.meshes.streaming()
        }
    }

    /// Whether the last [`Renderer::render`] took bounce light whose probes settle still.
    ///
    /// True while the traced scene is still building hierarchies, until the reset that follows has
    /// run, while entering probes remain unsettled, for the first updates after a reset's are warm, or
    /// while a post-cut or octave-step burst is active. Decoupled from asset streaming.
    pub fn bounce_light_settling(&self) -> bool {
        self.bounce_settling
    }

    /// Answers that came in during the last [`Renderer::render`]: each pick's tag, and the ID read,
    /// as [`PixelPick`] says.
    pub fn picked(&self) -> &[(u64, u64)] {
        self.picks.answered()
    }

    /// The images [`ViewMode::Image`] finds, made by the last frame that
    /// [`RenderData::list_images`] asked.
    ///
    /// They're the graph's own images before the show's pass, except the antialiasing's, which a
    /// frame showing an image skips. They're in the order made, each name once, as its last image,
    /// which is the one a show finds. None for a frame with no view to draw. Empty before such a
    /// frame.
    pub fn images(&self) -> &[FrameImage] {
        &self.images
    }

    /// How many paths each pixel of the last frame took, if it showed [`ViewMode::PathTraced`] and
    /// the renderer traces ([`Tracing`]).
    ///
    /// It rises by up to a few each frame to the samples asked for. It starts over as what the
    /// paths read changes, as `ViewMode::PathTraced` says. Walking hierarchies, it stays 0 while a
    /// frame leaves out an instance until its mesh's hierarchy is built and copied.
    pub fn path_traced(&self) -> Option<u32> {
        self.traced
    }

    /// How many pipelines the UI's pass has made: one per format of target a UI has drawn into.
    /// For the GPU tests.
    #[cfg(feature = "egui")]
    #[doc(hidden)]
    pub fn ui_pipelines(&self) -> usize {
        self.passes.ui.pipelines()
    }

    /// How many frames have shown a blurred view as an earlier frame left it
    /// ([`RenderData::view_blur`]), rather than drawn it. For the GPU tests.
    #[doc(hidden)]
    pub fn frames_kept(&self) -> u64 {
        self.kept_view.shown()
    }

    /// Has the device make buffers of at most `bytes`, as a GPU of a smaller `maxBufferSize` or
    /// `maxMemoryAllocationSize` would. For the GPU tests, because real limits are at least 1 GiB.
    #[doc(hidden)]
    pub fn limit_buffers(&self, bytes: u64) {
        gg_gpu::harness::limit_buffers(&self.device, bytes);
    }

    /// Whether rays are traced through ray queries, not by walks or Metal's rays. For the GPU tests.
    #[doc(hidden)]
    pub fn queries_rays(&self) -> bool {
        self.device.ray_query()
    }

    /// Has the device's later buffers, and memory for a frame's images, fail for want of memory
    /// past `headroom` bytes more than they hold now. For the GPU tests, as a GPU whose memory runs
    /// out there.
    #[doc(hidden)]
    pub fn limit_memory(&self, headroom: u64) {
        gg_gpu::harness::limit_memory(&self.device, headroom);
    }

    /// The GPU's name, such as `NVIDIA GeForce RTX 4090`.
    pub fn gpu_name(&self) -> &str {
        self.device.name()
    }

    /// The names of the GPUs a player may choose, as the renderer started: the best first
    /// ([`Device::gpus`](gg_gpu::Device::gpus)).
    pub fn gpus(&self) -> &[String] {
        self.device.gpus()
    }

    /// How the renderer uploads meshes and textures.
    pub fn upload_path(&self) -> UploadPath {
        self.device.upload_path()
    }

    /// GPU memory in use, and the driver's budget for the process, as
    /// [`gg_gpu::Device::memory_budget`] says.
    pub fn memory_budget(&self) -> MemoryBudget {
        self.device.memory_budget()
    }

    /// What the frames' arenas hold of the geometry, instances and UI copied to the GPU, and the
    /// most a frame has taken, as [`Arenas`] says.
    pub fn arenas(&self) -> Arenas {
        self.frames.arenas()
    }

    /// The GPU's pipeline cache, for a later run's [`Settings::pipeline_cache`].
    ///
    /// `None` for a renderer made without one, and once the renderer has failed. A lost or
    /// out-of-memory device may hand back what no driver should be given.
    pub fn pipeline_cache(&self) -> Result<Option<Vec<u8>>> {
        if self.failed {
            return Ok(None);
        }
        self.device.pipeline_cache()
    }

    /// Whether pipelines are being made ahead of the frames that need them, for GPU tests.
    #[doc(hidden)]
    pub fn makes_ahead(&self) -> bool {
        self.ahead.makes()
    }

    /// Whether the pipeline cache may hold more than [`Settings::pipeline_cache`] gave it, so that
    /// saving it keeps something.
    pub fn pipeline_cache_grew(&self) -> bool {
        self.device.pipeline_cache_grew()
    }

    /// Copies the last frame rendered offscreen to the CPU: tightly packed rows of sRGB-encoded
    /// RGBA8 pixels, top row first. `None` for a renderer with a window.
    pub fn read_back(&mut self) -> Result<Option<Vec<u8>>> {
        match &mut self.output {
            Output::Window(_) => Ok(None),
            Output::Offscreen(image, ..) => image.read_back().map(Some),
        }
    }

    /// The game's view as the last [`Renderer::render`] read it back ([`RenderData::read_view`]),
    /// with its outline but not the UI.
    ///
    /// Waits for the GPU to finish that frame, holding back the next. `None` if that call read no
    /// view back: the view had no area or showed pixels, or there was nothing to render into.
    pub fn view_read(&self) -> Result<Option<ImageRead<'_>>> {
        self.view_read_in(self.view_read.frame)
    }

    /// The frame that the last [`Renderer::render`] read the view back in, for
    /// [`view_read_in`](Self::view_read_in), or 0 if it read none.
    pub fn view_frame(&self) -> u64 {
        self.view_read.frame
    }

    /// [`view_read`](Self::view_read) of `frame`, as [`view_frame`](Self::view_frame) gave it: the last,
    /// or the one before, so that a caller drawing many views reads each as the GPU draws the next.
    ///
    /// `None` once a frame after those has read its view.
    pub fn view_read_in(&self, frame: u64) -> Result<Option<ImageRead<'_>>> {
        if frame == 0 {
            return Ok(None);
        }
        self.frames.image_read(frame)
    }

    /// Has later frames read the view's light back, as [`Renderer::light_read`] gives it: the
    /// paths' colors where the view shows [`ViewMode::PathTraced`], else what the tonemapping reads.
    ///
    /// The tool API's captures of light and the GPU tests compare it with other renderers' as
    /// floats. A frame that reads its view back ([`RenderData::read_view`]) reads none.
    pub fn read_light(&mut self, read: bool) {
        self.read_light = read;
    }

    /// Has paths traced evaluate rough glass's refraction as Cycles does: a normal of its
    /// microsurface that faces away from either way scatters light, where the textbook BTDF
    /// scatters none (shaders/trace.slang's `glass_scattered`). For the GPU tests, which hold the
    /// rest of rough glass to Cycles' renders.
    #[doc(hidden)]
    pub fn trace_glass_as_cycles(&mut self, as_cycles: bool) {
        self.glass_as_cycles = as_cycles;
    }

    /// Has paths traced layer a sheen, a clearcoat, and a dielectric's coat, over what's below as
    /// Cycles' Principled BSDF does: scaled by 1 less its estimate of the coat's albedo toward the
    /// view alone (shaders/trace.slang's `cycles_layer_albedo`). `table` is that estimate's,
    /// Cycles' `ggx_gen_schlick_ior_s`, 32 by 32 by 32. For the GPU tests, which hold the coats'
    /// own light, and the rest of what's coated, to Cycles' renders.
    ///
    /// # Errors
    ///
    /// - If the GPU is out of memory.
    #[doc(hidden)]
    pub fn trace_layers_as_cycles(&mut self, table: Option<Vec<f32>>) -> Result<()> {
        self.cycles_layers = match table {
            Some(table) => Some(ggx_layers::CyclesLayers::new(&self.device, table)?),
            None => None,
        };
        Ok(())
    }

    /// Has the lights of a size that paths traced find light what's inside their spheres too, and
    /// show behind smooth thin glass, as Cycles' do. The engine's shine outward alone, and stay hidden
    /// from the camera behind what leaves its way straight (shaders/trace.slang's `shone_from` and
    /// `meet`). For the GPU tests, which hold the rest of them to Cycles' renders.
    #[doc(hidden)]
    pub fn trace_lights_as_cycles(&mut self, as_cycles: bool) {
        self.lights_as_cycles = as_cycles;
    }

    /// The view's light as the last [`Renderer::render`] read it back ([`Renderer::read_light`]):
    /// each pixel's light, exposed, before tonemapping and the canvas, as linear RGBA in 16-bit
    /// floats.
    ///
    /// Waits for the GPU to finish that frame, holding back the next. `None` if that call read none.
    pub fn light_read(&self) -> Result<Option<ImageRead<'_>>> {
        if self.light_read == 0 {
            return Ok(None);
        }
        self.frames.image_read(self.light_read)
    }

    /// What validation reports. It outlives the renderer, so it also counts reports during
    /// shutdown.
    pub fn validation(&self) -> Validation {
        self.instance.validation()
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec4;

    use crate::frame::canvas_projection;

    /// The canvas's corners are the view's. Its bottom left is at clip space's bottom left, whose Y
    /// points down. Every point is at the near plane.
    #[test]
    fn the_canvas_spans_the_views_pixels_at_its_near_plane() {
        let clip = canvas_projection([400, 300]);
        let at = |x: f32, y: f32, z: f32| clip * Vec4::new(x, y, z, 1.0);
        assert_eq!(at(0.0, 0.0, 0.0), Vec4::new(-1.0, 1.0, 1.0, 1.0));
        assert_eq!(at(400.0, 300.0, -7.0), Vec4::new(1.0, -1.0, 1.0, 1.0));
        assert_eq!(at(100.0, 225.0, 3.0), Vec4::new(-0.5, -0.5, 1.0, 1.0));
    }
}
