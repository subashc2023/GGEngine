//! The render thread, `gg-render`, renders each frame while the main thread runs the next.
//!
//! ARCHITECTURE.md's Threads describes the design. The main thread hands the renderer over with a
//! frame's render data once the frame's UI is drawn and tessellated. It takes the renderer back
//! once the next frame's UI is, waiting if need be. Where frames rest, it waits as each ends
//! instead, before the next reads its input ([`Pace`](crate::pace::Pace)). While the renderer is
//! back, the main thread tells it the windows' sizes, opens and closes their swapchains, and at the
//! end drops it. The render thread rebuilds a swapchain whose window changed size as it acquires
//! the next image. Only one thread at a time calls the renderer.

use std::any::Any;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
#[cfg(feature = "dev")]
use std::sync::Arc;
#[cfg(feature = "dev")]
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
#[cfg(not(target_os = "windows"))]
use std::sync::mpsc::{Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gg_core::math::{DVec3, Vec4};
use gg_core::{Error, Result};
use gg_renderer::{
    Antialiasing, DEFAULT_UPLOAD_BUDGET, DrawCounts, Draws, MemoryBudget, Outline, PixelPick,
    Pixels, RenderData, Renderer, Streaming, Tonemapper, Uploads, Viewpoint, Viewport,
};

use crate::alarm::Alarm;
use crate::codes;
use crate::perf;
#[cfg(feature = "dev")]
use crate::viewports::Drawn;
// The main thread's wait for the renderer answers what the driver sends its windows meanwhile.
#[cfg(target_os = "windows")]
use crate::windows_wait::{Receiver, SyncSender, sync_channel as back_channel};

/// A frame's render data: plain data the main thread fills in and the render thread renders.
///
/// Its draws, uploads and picks keep their memory from frame to frame. So do the answers to picks
/// it brings back. Its UI is made anew each frame.
pub(crate) struct Extracted {
    /// Set where the main thread rests once it hands the frame over ([`Pace`](crate::pace::Pace)).
    /// The render thread then keeps the renderer until the next frame can render without a wait,
    /// and for this long after the GPU finishes the frame before this one.
    pub(crate) rest: Option<Duration>,
    pub(crate) clear_color: [f32; 4],
    pub(crate) tonemapper: Tonemapper,
    pub(crate) antialiasing: Antialiasing,
    /// See [`RenderData::render_scale`].
    pub(crate) render_scale: f32,
    /// See [`RenderData::frame_time`].
    pub(crate) frame_time: Option<Duration>,
    /// See [`RenderData::display`].
    pub(crate) display: gg_renderer::DisplayOutput,
    /// See [`RenderData::view_blur`].
    pub(crate) view_blur: f32,
    /// See [`RenderData::exposure`].
    pub(crate) exposure: f32,
    /// See [`RenderData::emission_luminance`].
    pub(crate) emission_luminance: Option<f32>,
    pub(crate) auto_exposure: Option<gg_renderer::AutoExposure>,
    /// An exposure value for the game's view's auto exposure to adapt anew from, a restored run's
    /// ([`Renderer::adapt_from`]), which the render thread takes.
    pub(crate) adapt_from: Option<f32>,
    /// See [`RenderData::from_viewport`]; never without `dev`.
    pub(crate) from_viewport: bool,
    /// Keeps its memory.
    pub(crate) lights: Vec<gg_renderer::RenderLight>,
    /// This field and those after it, through `lens`, come from the world's environment.
    pub(crate) sky: Option<gg_renderer::SkyImage>,
    pub(crate) bloom: f32,
    pub(crate) color_grading: gg_renderer::ColorGrading,
    pub(crate) ambient_occlusion: Option<gg_renderer::AmbientOcclusion>,
    pub(crate) bounce_light: Option<gg_renderer::BounceLight>,
    pub(crate) fog: Option<gg_renderer::Fog>,
    pub(crate) reflections: Option<gg_renderer::Reflections>,
    pub(crate) atmosphere: Option<gg_renderer::Atmosphere>,
    pub(crate) depth_of_field: Option<gg_renderer::DepthOfField>,
    pub(crate) motion_blur: Option<gg_renderer::MotionBlur>,
    pub(crate) lens: gg_renderer::Lens,
    /// See [`RenderData::shadow_quality`].
    pub(crate) shadow_quality: gg_renderer::ShadowQuality,
    /// The simulation's time in seconds as drawn.
    pub(crate) time: f32,
    pub(crate) viewport: Viewport,
    /// Whether nobody sees the view, because the canvas over it is black
    /// ([`Context::darken`](crate::Context::darken)).
    pub(crate) hidden: bool,
    /// When a frame last rendered.
    pub(crate) rendered_at: Option<Instant>,
    pub(crate) viewpoint: Viewpoint,
    /// See [`RenderData::origin`].
    pub(crate) origin: DVec3,
    /// See [`RenderData::cut`].
    pub(crate) cut: bool,
    /// See [`RenderData::jumped`].
    pub(crate) jumped: bool,
    pub(crate) draws: Draws,
    /// What the layers drew on the canvas, in the view's pixels.
    pub(crate) canvas: Draws,
    pub(crate) uploads: Uploads,
    /// Each pick's tag is the number of the context's ticket.
    pub(crate) picks: Vec<PixelPick>,
    /// The outline's color and width, for the draws of the IDs in `outline_ids`.
    ///
    /// `outline_ids` is sorted and holds the outlined entity and its descendants. It is kept from
    /// frame to frame, so frames don't allocate.
    pub(crate) outline: Option<(Vec4, f32)>,
    pub(crate) outline_ids: Vec<u64>,
    /// Answers to picks that came in as the frame rendered ([`Renderer::picked`]).
    pub(crate) picked: Vec<(u64, u64)>,
    pub(crate) ui: FrameUi,
    /// The pixels the view shows in place of what's drawn
    /// ([`Context::show_pixels`](crate::Context::show_pixels)).
    ///
    /// This field holds their size, `pixel_bytes` their bytes, and `pixels_new` whether they're new
    /// since a frame last rendered them. The bytes keep their memory from frame to frame.
    pub(crate) pixels: Option<[u32; 2]>,
    pub(crate) pixel_bytes: Vec<u8>,
    pub(crate) pixels_new: bool,
    /// Where the pixels show in the view and how large
    /// ([`Context::place_pixels`](crate::Context::place_pixels)).
    pub(crate) pixels_placed: Option<([i32; 2], [u32; 2])>,
    /// Textures whose images were being decoded at handoff, whose stand-ins the frame shows, and
    /// glyphs the frame's texts waited for, which it leaves out.
    pub(crate) loading: u32,
    /// Whether some of `loading` are such textures.
    pub(crate) decoding: bool,
    /// What the renderer was still streaming to the GPU after the frame ([`Renderer::streaming`]).
    /// Empty once everything added before is drawable, by its own shader.
    pub(crate) streaming: Streaming,
    /// Whether bounce light's probes were still settling after the frame
    /// ([`Renderer::bounce_light_settling`]).
    pub(crate) bounce_light_settling: bool,
    /// Whether lamps' shadows were still to be drawn after the frame, or fading
    /// ([`Renderer::lamp_shadows`]).
    pub(crate) lamps_settling: bool,
    /// What a development build's tools ask of the frame, and what it brings back for them.
    #[cfg(feature = "dev")]
    pub(crate) dev: ExtractedDev,
}

/// The most frames in a row that lamps' shadows count as settling, once nothing loads. Where many
/// lamps move each frame, some always wait for their turn.
pub(crate) const LAMPS_WAIT: u32 = 240;

/// The frames in a row that lamps' shadows were still to be drawn, with nothing loading.
#[derive(Default)]
pub(crate) struct LampsWait(u32);

impl LampsWait {
    /// Counts `frame`, back from the renderer, and answers whether lamps' shadows still settle.
    pub(crate) fn settle(&mut self, frame: &Extracted) -> bool {
        // What loads makes every lamp's tiles anew, so the wait counts from its end.
        let loads = frame.loading > 0 || !frame.streaming.is_empty();
        self.0 = if frame.lamps_settling && !loads {
            self.0.saturating_add(1)
        } else {
            0
        };
        frame.lamps_settling && self.0 <= LAMPS_WAIT
    }
}

/// What a development build's tools ask of a frame, and what the frame brings back for them.
#[cfg(feature = "dev")]
#[derive(Default)]
pub(crate) struct ExtractedDev {
    output: Option<Outcome>,
    /// Whether the frame reads the game's view back, for the tool API's captures.
    pub(crate) capture: bool,
    /// Whether what it reads back is the view's light, unrounded, in place of the view
    /// ([`Renderer::light_read`]).
    pub(crate) light: bool,
    /// A lone pixel request needs just its texel unless another client needs the whole view.
    pub(crate) capture_pixel: Option<[u32; 2]>,
    /// An ID to read with the capture, in view pixels. Extraction gives it a fresh ticket.
    pub(crate) probe: Option<PixelPick>,
    /// The view it read back, if asked and rendered.
    pub(crate) captured: Option<Result<Shot>>,
    /// The light it read back, if asked for it and rendered.
    pub(crate) lit: Option<Result<gg_api::pfm::Image>>,
    /// How many paths each pixel had taken, if the frame showed paths traced
    /// ([`Renderer::path_traced`]).
    pub(crate) path_traced: Option<u32>,
    /// The client the view is published to, as the tool API's `view` asked.
    pub(crate) publish: Option<Publish>,
    /// The revision of the tool API's viewport the frame drew with.
    pub(crate) viewport_revision: u64,
    /// Whether the frame is drawn without the viewport, for a capture of the game's own view.
    ///
    /// A bare frame leaves ordinary picks for the next frame that isn't bare.
    pub(crate) bare: bool,
    /// The view mode, if the viewport or a capture asks for one.
    pub(crate) view_mode: Option<crate::api::ViewMode>,
    /// Whether the frame lists the images a view mode finds, for the tool API's `images`.
    pub(crate) list_images: bool,
    /// The images listed ([`Renderer::images`]).
    pub(crate) images: Option<Vec<gg_renderer::FrameImage>>,
}

/// One frame travels to the renderer at a time. The API can read its result without waiting.
///
/// The channel returns the previous frame before `submit` resets the byte. No other data
/// travels with this byte, so a relaxed load suffices.
#[cfg(feature = "dev")]
#[derive(Clone, Default)]
pub(crate) struct Outcome(Arc<AtomicU8>);

#[cfg(feature = "dev")]
impl Outcome {
    pub(crate) fn submit(&self, frame: &mut Extracted) {
        frame.dev.output.get_or_insert_with(|| self.clone());
        self.0.store(0, Ordering::Relaxed);
    }

    fn finish(&self, rendered: &thread::Result<Rendered>) {
        let result = rendered
            .as_ref()
            .ok()
            .and_then(|r| r.presented.as_ref().ok());
        let output = match result {
            Some(true) => 1,
            Some(false) => 2,
            None => 3,
        };
        self.0.store(output, Ordering::Relaxed);
    }

    pub(crate) fn read(&self) -> gg_api::FrameOutput {
        match self.0.load(Ordering::Relaxed) {
            0 => gg_api::FrameOutput::Submitted,
            1 => gg_api::FrameOutput::Rendered,
            2 => gg_api::FrameOutput::Skipped,
            _ => gg_api::FrameOutput::Failed,
        }
    }
}

/// The client a game's view is published to, as the tool API's `view` asked.
///
/// - `writer`: the memory it made. Each frame that renders the view writes the memory once the GPU
///   has finished. A frame with `skip` (a capture of the game's own view) leaves it for the next.
/// - `ticks` run in the frame handed over, and when it `started`. The main thread sets both.
/// - `failed`: why a frame wasn't published, until the main thread takes it.
#[cfg(feature = "dev")]
pub(crate) struct Publish {
    pub(crate) writer: gg_api::view::Writer,
    pub(crate) skip: bool,
    pub(crate) ticks: u64,
    pub(crate) started: std::time::SystemTime,
    pub(crate) failed: Option<Error>,
}

/// The game's view as a frame rendered it, read back for the tool API's captures.
///
/// Its pixels are rows of RGBA8, sRGB-encoded, top row first.
#[cfg(feature = "dev")]
pub(crate) struct Shot {
    pub(crate) size: [u32; 2],
    pub(crate) pixels: Vec<u8>,
}

impl Default for Extracted {
    fn default() -> Self {
        Self {
            rest: None,
            clear_color: [0.0; 4],
            tonemapper: Tonemapper::None,
            antialiasing: Antialiasing::None,
            render_scale: 1.0,
            frame_time: None,
            display: gg_renderer::DisplayOutput::default(),
            view_blur: 0.0,
            exposure: 1.0,
            emission_luminance: None,
            auto_exposure: None,
            adapt_from: None,
            from_viewport: false,
            lights: Vec::new(),
            sky: None,
            bloom: 0.0,
            color_grading: gg_renderer::ColorGrading::IDENTITY,
            ambient_occlusion: None,
            bounce_light: None,
            fog: None,
            reflections: None,
            atmosphere: None,
            depth_of_field: None,
            motion_blur: None,
            lens: gg_renderer::Lens::NONE,
            shadow_quality: gg_renderer::ShadowQuality::default(),
            time: 0.0,
            viewport: Viewport {
                origin: [0, 0],
                size: [0, 0],
            },
            hidden: false,
            rendered_at: None,
            viewpoint: Viewpoint::default(),
            origin: DVec3::ZERO,
            cut: true,
            jumped: false,
            draws: Draws::default(),
            canvas: Draws::default(),
            uploads: Uploads::default(),
            picks: Vec::new(),
            outline: None,
            outline_ids: Vec::new(),
            picked: Vec::new(),
            ui: FrameUi::default(),
            pixels: None,
            pixel_bytes: Vec::new(),
            pixels_new: false,
            pixels_placed: None,
            loading: 0,
            decoding: false,
            streaming: Streaming::default(),
            bounce_light_settling: false,
            lamps_settling: false,
            #[cfg(feature = "dev")]
            dev: ExtractedDev::default(),
        }
    }
}

/// A frame's UI, as egui's passes drew it and the main thread tessellated it. The default is a
/// frame's that ran no pass.
#[cfg(feature = "dev")]
pub(crate) struct FrameUi {
    /// The main window's, and its texture changes.
    pub(crate) primitives: Vec<egui::ClippedPrimitive>,
    pub(crate) textures: TextureChanges,
    pub(crate) pixels_per_point: f32,
    /// What the windows of their own drew, in the order their passes ran.
    pub(crate) windows: Vec<Drawn>,
}

#[cfg(feature = "dev")]
impl Default for FrameUi {
    fn default() -> Self {
        Self {
            primitives: Vec::new(),
            textures: TextureChanges::default(),
            pixels_per_point: 1.0,
            windows: Vec::new(),
        }
    }
}

/// A frame's UI: none, in a build without `dev`.
#[cfg(not(feature = "dev"))]
#[derive(Default)]
pub(crate) struct FrameUi {}

/// Changes to egui's textures, for the renderer to apply.
///
/// egui asserts in debug builds that none are dropped unapplied. The renderer applies the changes
/// of every frame it's handed. So only an unrendered frame drops any: a run ending on an error, a
/// panic or its last frame. This type clears them first.
#[cfg(feature = "dev")]
#[derive(Default)]
pub(crate) struct TextureChanges(pub(crate) egui::TexturesDelta);

#[cfg(feature = "dev")]
impl Drop for TextureChanges {
    fn drop(&mut self) {
        self.0.clear();
    }
}

#[derive(Debug)]
pub(crate) struct Rendered {
    /// Whether it presented ([`Renderer::render`]).
    pub(crate) presented: Result<bool>,
    /// Time taken, waits included.
    pub(crate) render: Duration,
    /// Its waits ([`Renderer::waited`]) plus, for a view read back, the GPU wait and the wait for
    /// the client to take the frame published before. The rest before the next frame too
    /// ([`Extracted::rest`]).
    pub(crate) wait: Duration,
    /// Of the rest of the time, the part spent copying the view into the published client's memory.
    pub(crate) publish: Duration,
    pub(crate) drawn: DrawCounts,
    /// GPU time of the frame two before ([`Renderer::gpu_time`]).
    pub(crate) gpu: Option<Duration>,
    /// GPU time of that frame's stages ([`Renderer::stage_times`]).
    pub(crate) stages: perf::StageTimes,
    /// The game's view's exposure value, as its auto exposure adapted it ([`Renderer::adapted`]).
    pub(crate) adapted: Option<f32>,
}

/// The most bytes of meshes and textures that a frame nobody sees copies to the GPU.
const HIDDEN_UPLOADS: u64 = 128 << 20;

/// The most sixtieths of a second that a frame seen copies for.
const MOST_SIXTIETHS: f64 = 4.0;

/// The most bytes of meshes and textures that a frame copies to the GPU, `since` the last one began.
///
/// One that's seen takes [`DEFAULT_UPLOAD_BUDGET`] for each sixtieth of a second, so a scene whose
/// frames are slow loads as fast as another.
fn upload_budget(hidden: bool, since: Option<Duration>) -> u64 {
    if hidden {
        return HIDDEN_UPLOADS;
    }
    let sixtieths = since.map_or(1.0, |since| since.as_secs_f64() * 60.0);
    (DEFAULT_UPLOAD_BUDGET as f64 * sixtieths.clamp(1.0, MOST_SIXTIETHS)) as u64
}

/// What renders frames on the render thread: the renderer, or a test's stand-in.
pub(crate) trait Render: Send + 'static {
    /// Renders `frame`.
    ///
    /// It takes what it applies (uploads, texture changes) and replaces the frame's answers to
    /// picks.
    fn render(&mut self, frame: &mut Extracted) -> Rendered;

    /// Waits until the next frame can render without a wait ([`Renderer::await_next`]).
    ///
    /// A test's stand-in waits for nothing.
    fn await_next(&mut self) -> Result<Option<Instant>> {
        Ok(None)
    }

    /// The GPU's memory in use and its budget ([`Renderer::memory_budget`]).
    ///
    /// `None` for a test's stand-in.
    fn memory_budget(&self) -> Option<MemoryBudget> {
        None
    }
}

impl Render for Renderer {
    fn render(&mut self, frame: &mut Extracted) -> Rendered {
        let start = Instant::now();
        if let Some(adapted) = frame.adapt_from.take() {
            self.adapt_from(adapted);
        }
        #[cfg(feature = "dev")]
        let read_light = frame.dev.capture && frame.dev.light;
        #[cfg(feature = "dev")]
        let read_view = !read_light
            && (frame.dev.capture || frame.dev.publish.as_ref().is_some_and(|p| !p.skip));
        #[cfg(not(feature = "dev"))]
        let read_view = false;
        #[cfg(feature = "dev")]
        {
            self.read_light(read_light);
            if read_light {
                // What follows the light, or changes it as a camera would. The frame after has
                // them again, as extraction sets them each frame.
                frame.bloom = 0.0;
                frame.depth_of_field = None;
                frame.motion_blur = None;
                frame.lens = gg_renderer::Lens::NONE;
                frame.view_blur = 0.0;
            }
        }
        #[cfg(feature = "dev")]
        let read_picks = !frame.dev.bare;
        #[cfg(not(feature = "dev"))]
        let read_picks = true;
        #[cfg(feature = "dev")]
        let view_mode = frame
            .dev
            .view_mode
            .as_ref()
            .map(crate::api::ViewMode::renderer);
        #[cfg(not(feature = "dev"))]
        let view_mode = None;
        // A tool that reads the view's light, or how it's made, sees under the canvas.
        #[cfg(feature = "dev")]
        let hidden = frame.hidden && !read_light && view_mode.is_none();
        #[cfg(not(feature = "dev"))]
        let hidden = frame.hidden;
        self.hide_view(hidden);
        self.expect_assets(frame.decoding);
        let last = frame.rendered_at.replace(start);
        self.set_upload_budget(upload_budget(hidden, last.map(|last| start - last)));
        #[cfg(feature = "dev")]
        let list_images = frame.dev.list_images;
        #[cfg(not(feature = "dev"))]
        let list_images = false;
        let pixels = frame.pixels.map(|size| {
            let (at, shown) = frame.pixels_placed.unwrap_or(([0, 0], size));
            Pixels {
                size,
                bytes: frame.pixels_new.then_some(&frame.pixel_bytes[..]),
                at,
                shown,
            }
        });
        #[cfg(feature = "dev")]
        let uploading = frame.uploads.uploads_assets();
        let data = RenderData {
            clear_color: frame.clear_color,
            tonemapper: frame.tonemapper,
            antialiasing: frame.antialiasing,
            render_scale: frame.render_scale,
            frame_time: frame.frame_time,
            display: frame.display,
            view_blur: frame.view_blur,
            exposure: frame.exposure,
            emission_luminance: frame.emission_luminance,
            auto_exposure: frame.auto_exposure,
            from_viewport: frame.from_viewport,
            time: frame.time,
            lights: &frame.lights,
            sky: frame.sky,
            bloom: frame.bloom,
            color_grading: frame.color_grading,
            ambient_occlusion: frame.ambient_occlusion,
            bounce_light: frame.bounce_light,
            fog: frame.fog,
            reflections: frame.reflections,
            atmosphere: frame.atmosphere,
            depth_of_field: frame.depth_of_field,
            motion_blur: frame.motion_blur,
            shadow_quality: frame.shadow_quality,
            lens: frame.lens,
            viewport: frame.viewport,
            viewpoint: frame.viewpoint,
            origin: frame.origin,
            cut: frame.cut,
            jumped: frame.jumped,
            uploads: &mut frame.uploads,
            draws: &frame.draws,
            canvas: &frame.canvas,
            picks: &frame.picks,
            read_picks,
            outline: frame.outline.map(|(color, width)| Outline {
                ids: &frame.outline_ids,
                color,
                width,
            }),
            read_view,
            list_images,
            pixels,
            view_mode,
        };
        // New assets' uploads and their streaming take a development build seconds, like a large
        // model's first frame. Meanwhile `ping` says the game is loading, not hung.
        #[cfg(feature = "dev")]
        let _loading = (uploading || !self.streaming().is_empty()).then(crate::api::loading);
        #[cfg(feature = "dev")]
        let presented = {
            let ui = gg_renderer::EguiFrame {
                primitives: &frame.ui.primitives,
                textures: &mut frame.ui.textures.0,
                pixels_per_point: frame.ui.pixels_per_point,
            };
            let mut windows: Vec<_> = frame.ui.windows.iter_mut().map(Drawn::egui_frame).collect();
            let [width, height] = frame.viewport.size;
            // An outside pixel still answers with this frame's dimensions and no color.
            let pixel = frame.dev.capture_pixel.map(|[x, y]| {
                [
                    x.min(width.saturating_sub(1)),
                    y.min(height.saturating_sub(1)),
                ]
            });
            self.render_with_ui_and_probe(data, ui, &mut windows, frame.dev.probe, pixel)
        };
        #[cfg(not(feature = "dev"))]
        let presented = Renderer::render(self, data);
        let rendered = matches!(presented, Ok(true));
        // Until a frame renders them, into a view with an area, the pixels stay new.
        let [width, height] = frame.viewport.size;
        frame.pixels_new &= !(rendered && width > 0 && height > 0);
        frame.picked.clear();
        frame.picked.extend_from_slice(self.picked());
        frame.streaming = self.streaming();
        frame.bounce_light_settling = self.bounce_light_settling();
        frame.lamps_settling = self.lamp_shadows().settling;
        #[cfg(feature = "dev")]
        if list_images && rendered {
            frame.dev.images = Some(self.images().to_vec());
        }
        #[cfg(feature = "dev")]
        {
            frame.dev.path_traced = self.path_traced().filter(|_| rendered);
        }
        #[cfg(feature = "dev")]
        let (waited, publish) = if read_light && rendered {
            (frame.take_light(self), Duration::ZERO)
        } else if read_view && rendered {
            frame.take_view(self)
        } else {
            (Duration::ZERO, Duration::ZERO)
        };
        #[cfg(not(feature = "dev"))]
        let (waited, publish) = (Duration::ZERO, Duration::ZERO);
        let drawn = self.drawn();
        gg_core::plot!("draws", drawn.draws as f64);
        gg_core::plot!("instances", drawn.instances as f64);
        gg_core::plot!("triangles", drawn.triangles as f64);
        Rendered {
            presented,
            render: start.elapsed(),
            wait: self.waited() + waited,
            publish,
            drawn,
            gpu: self.gpu_time(),
            stages: perf::stage_times(self.stage_times()),
            adapted: self.adapted(),
        }
    }

    fn await_next(&mut self) -> Result<Option<Instant>> {
        Renderer::await_next(self)
    }

    fn memory_budget(&self) -> Option<MemoryBudget> {
        Some(Renderer::memory_budget(self))
    }
}

#[cfg(feature = "dev")]
impl Extracted {
    /// Waits for the GPU and takes the view's light, once the frame has rendered and read it back.
    /// Returns the wait.
    fn take_light(&mut self, renderer: &Renderer) -> Duration {
        let start = Instant::now();
        let read = renderer.light_read();
        let waited = start.elapsed();
        let light = read.and_then(|read| {
            let read = read.ok_or_else(|| {
                let message = "the game's view has no light, as while it has no area, or shows \
                               pixels from elsewhere, as the editor shows a game's";
                Error::new(codes::API_NO_VIEW, message)
            })?;
            let mut bytes = vec![0; read.bytes() as usize];
            read.read_into(&mut bytes)?;
            let half = |low, high| gg_core::math::from_half(u16::from_le_bytes([low, high]));
            let pixels = bytes.as_chunks::<8>().0.iter();
            Ok(gg_api::pfm::Image {
                size: read.size(),
                pixels: pixels
                    .map(|&[r, r2, g, g2, b, b2, ..]| [half(r, r2), half(g, g2), half(b, b2)])
                    .collect(),
            })
        });
        self.dev.lit = Some(light);
        waited
    }

    /// Waits for the GPU and takes the view, once the frame has rendered and read the view back.
    ///
    /// Captures get a copy of the view, or the error. Unless publishing is skipped, the client's
    /// memory gets the view with the viewpoint and viewport revision it was drawn with. If the view
    /// can't be published, the reason why is kept.
    ///
    /// A published frame first waits, up to [`crate::api::PACED`], for the client to take the one
    /// published before. So the frame was made while the client held that one, and the client
    /// skips none.
    ///
    /// Returns the waits, for the GPU and the client, and the copy into the client's memory.
    fn take_view(&mut self, renderer: &Renderer) -> (Duration, Duration) {
        let start = Instant::now();
        let read = renderer.view_read();
        let waited = start.elapsed();
        let read = match read {
            Ok(Some(read)) => read,
            Ok(None) => {
                if self.dev.capture {
                    let message = "the game's view has no area, as while another panel's tab shows \
                                   over it, or shows pixels from elsewhere, as the editor shows a \
                                   game's";
                    self.dev.captured = Some(Err(Error::new(codes::API_NO_VIEW, message)));
                }
                return (waited, Duration::ZERO);
            }
            Err(error) => {
                if let Some(publish) = self.dev.publish.as_mut().filter(|publish| !publish.skip) {
                    publish.failed = Some(Error::new(codes::API_VIEW, format!("{error:#}")));
                }
                if self.dev.capture {
                    self.dev.captured = Some(Err(error));
                }
                return (waited, Duration::ZERO);
            }
        };
        let size = read.size();
        if self.dev.capture {
            let mut pixels = vec![0; size[0] as usize * size[1] as usize * 4];
            self.dev.captured = Some(read.read_into(&mut pixels).map(|()| Shot { size, pixels }));
        }
        let viewpoint = crate::api::api_viewpoint(&self.viewpoint);
        let Some(publish) = self.dev.publish.as_mut().filter(|publish| !publish.skip) else {
            return (waited, Duration::ZERO);
        };
        let pacer = publish.writer.pacer();
        let waited = waited + pacer.wait_taken(pacer.published(), crate::api::PACED);
        let copying = Instant::now();
        let (ticks, started) = (publish.ticks, publish.started);
        let published = (publish.writer).try_publish(
            size,
            ticks,
            started,
            viewpoint,
            self.dev.viewport_revision,
            |pixels| read.read_into(pixels),
        );
        let failed = match published {
            Err(error) => Some(Error::new(codes::API_VIEW, error.to_string())),
            Ok(Err(error)) => Some(error),
            Ok(Ok(_)) => None,
        };
        if failed.is_some() {
            publish.failed = failed;
        }
        (waited, copying.elapsed())
    }
}

pub(crate) struct RenderThread<R: Render = Renderer> {
    /// The renderer and its last frame, while back.
    home: Option<Box<Trip<R>>>,
    /// How the last frame rendered, once the renderer is back early ([`rest`](Self::rest)), until
    /// it's taken.
    early: Option<thread::Result<Rendered>>,
    /// Sends to the render thread, until the thread is to end.
    to: Option<mpsc::SyncSender<Box<Trip<R>>>>,
    from: Receiver<Box<Trip<R>>>,
    thread: Option<JoinHandle<()>>,
}

/// What goes to the render thread and back each frame.
///
/// Only one exists, made as the thread starts.
struct Trip<R> {
    renderer: R,
    frame: Extracted,
    /// How rendering went, or the panic it ended in, as it comes back.
    rendered: Option<thread::Result<Rendered>>,
}

impl<R: Render> RenderThread<R> {
    /// Starts the render thread, which `renderer` renders on. Fails with `engine.render_thread` if
    /// the thread can't start.
    pub(crate) fn start(renderer: R) -> Result<Self> {
        let failed = |error| {
            Error::new(codes::ENGINE_RENDER_THREAD, "can't start the render thread")
                .with_source(error)
        };
        // One trip, so neither thread waits to send.
        let (to, handed) = mpsc::sync_channel(1);
        let (back, from) = back_channel(1).map_err(failed)?;
        let thread = thread::Builder::new()
            // Within the 15 bytes Linux keeps of a thread's name.
            .name("gg-render".to_owned())
            .spawn(move || serve(&handed, &back))
            .map_err(failed)?;
        Ok(Self {
            home: Some(Box::new(Trip {
                renderer,
                frame: Extracted::default(),
                rendered: None,
            })),
            early: None,
            to: Some(to),
            from,
            thread: Some(thread),
        })
    }

    /// The renderer, while it's back.
    ///
    /// # Panics
    ///
    /// If it's away, rendering a frame.
    pub(crate) fn renderer(&mut self) -> &mut R {
        let trip = (self.home.as_mut())
            .expect("the renderer is back between taking it and handing it over");
        &mut trip.renderer
    }

    /// The frame last rendered, with what it brought back, while it's back.
    ///
    /// # Panics
    ///
    /// If it's away, rendering a frame.
    pub(crate) fn frame(&self) -> &Extracted {
        let trip = (self.home.as_ref()).expect("the frame is back between frames");
        &trip.frame
    }

    /// The frame last rendered, while it's back, to take what it brought back.
    ///
    /// The caller also sets on it what the next handover is to do, because the next handover fills
    /// in the same frame.
    ///
    /// # Panics
    ///
    /// If it's away, rendering a frame.
    #[cfg(feature = "dev")]
    pub(crate) fn frame_mut(&mut self) -> &mut Extracted {
        let trip = (self.home.as_mut()).expect("the frame is back between frames");
        &mut trip.frame
    }

    /// Hands the renderer over to render the frame `fill` fills in, while the main thread runs the
    /// next.
    ///
    /// `fill` starts from what the previous frame left.
    ///
    /// # Panics
    ///
    /// - If it's away already.
    /// - If the render thread ended in a panic: the panic is resumed.
    pub(crate) fn hand(&mut self, fill: impl FnOnce(&mut Extracted)) {
        let home = (self.home.as_mut()).expect("the renderer is handed over once a frame");
        // The frame is filled in while the renderer is back. So a panic while filling leaves the
        // renderer back, to drop as usual. It isn't dropped with the frame while dropping this
        // waits for it to come back.
        fill(&mut home.frame);
        let trip = (self.home.take()).expect("filling the frame leaves the renderer back");
        let to = (self.to.as_ref()).expect("the render thread runs until it stops");
        if let Err(mpsc::SendError(trip)) = to.send(trip) {
            self.home = Some(trip);
            let panic = self.died();
            panic::resume_unwind(panic);
        }
    }

    /// Takes the renderer back once it's rendered the frame, waiting if need be.
    ///
    /// Returns how rendering went, or `None` if the renderer was back already. A panic while
    /// rendering resumes here, with the renderer back.
    pub(crate) fn take(&mut self) -> Option<Rendered> {
        match self.early.take().or_else(|| self.back())? {
            Ok(rendered) => Some(rendered),
            Err(panic) => panic::resume_unwind(panic),
        }
    }

    /// Waits until the renderer is back, and leaves how rendering went to the next
    /// [`take`](Self::take).
    pub(crate) fn rest(&mut self) {
        if let Some(rendered) = self.back() {
            self.early = Some(rendered);
        }
    }

    /// Like [`take`](Self::take), then ends the thread for good.
    pub(crate) fn stop(mut self) -> (R, Option<Rendered>) {
        let rendered = self.take();
        self.end();
        let trip = (self.home.take()).expect("the renderer is back");
        (trip.renderer, rendered)
    }

    /// Replaces the renderer, for a restart in place.
    ///
    /// It takes the renderer back once it's rendered the frame, and ends the thread. Then it starts
    /// another thread on what `make` makes, given the old renderer to drop. How that frame went is
    /// ignored. The view's client keeps its memory: the new thread publishes to it as the old one
    /// did, so an embedded run's tool goes on showing the view.
    ///
    /// Fails when `make` fails, leaving no renderer. Fails with `engine.render_thread` if the
    /// thread can't start.
    #[cfg(feature = "dev")]
    pub(crate) fn renew(&mut self, make: impl FnOnce(R) -> Result<R>) -> Result<()> {
        let _ = self.take();
        self.end();
        let mut trip = (self.home.take()).expect("the renderer is back");
        let publish = trip.frame.dev.publish.take();
        *self = Self::start(make(trip.renderer)?)?;
        self.frame_mut().dev.publish = publish;
        Ok(())
    }

    fn back(&mut self) -> Option<thread::Result<Rendered>> {
        if self.home.is_some() {
            return None;
        }
        let _zone = gg_core::zone!("wait for the render thread");
        let Ok(mut trip) = self.from.recv() else {
            return Some(Err(self.died()));
        };
        let rendered = trip.rendered.take();
        self.home = Some(trip);
        rendered
    }

    /// The panic the thread ended in outside a frame, without handing the renderer back.
    fn died(&mut self) -> Box<dyn Any + Send> {
        match self.thread.take().map(JoinHandle::join) {
            Some(Err(panic)) => panic,
            _ => Box::new("the render thread ended without handing the renderer back"),
        }
    }

    /// Ends the thread, with the renderer back.
    ///
    /// The thread's loop ends once nothing more can be sent.
    fn end(&mut self) {
        self.to = None;
        if let Some(thread) = self.thread.take() {
            // The thread panics only in frames, and those panics come back with the renderer.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the thread panics only in frames, and those come back with the renderer"
            )]
            let _ = thread.join();
        }
    }
}

impl<R: Render> Drop for RenderThread<R> {
    /// Like [`RenderThread::stop`], for a run that ends on an error or a panic.
    ///
    /// The renderer drops here, on the main thread, before the windows it presents to. How its
    /// frame went is ignored.
    fn drop(&mut self) {
        let _ = self.back();
        self.end();
    }
}

/// Waits until the next frame can render without a wait, and until `late` after the GPU let it.
/// Counts the wait in `rendered`, whose frame fails if the wait does.
fn rest<R: Render>(renderer: &mut R, alarm: &Alarm, late: Duration, rendered: &mut Rendered) {
    let start = Instant::now();
    match renderer.await_next() {
        // Where the GPU was done already, it has nothing left to do, so the next frame is late as
        // it is.
        Ok(freed) => freed.map_or((), |freed| alarm.wait_until(freed + late)),
        Err(error) => rendered.presented = Err(error),
    }
    let rested = start.elapsed();
    rendered.render += rested;
    rendered.wait += rested;
}

/// Runs the render thread: renders each frame handed to it and hands it back.
///
/// It stops once nothing more can be sent.
fn serve<R: Render>(handed: &mpsc::Receiver<Box<Trip<R>>>, back: &SyncSender<Box<Trip<R>>>) {
    let alarm = Alarm::default();
    while let Ok(mut trip) = handed.recv() {
        let Trip {
            renderer,
            frame,
            rendered,
        } = &mut *trip;
        // Unwinding drops nothing of the trip, and the trip goes back as usual. The panic resumes
        // on the main thread, and the main thread drops the renderer.
        let result = panic::catch_unwind(AssertUnwindSafe(|| renderer.render(frame)));
        #[cfg(feature = "dev")]
        if let Some(output) = &frame.dev.output {
            output.finish(&result);
        }
        let result = result.and_then(|mut rendered| {
            if let (Some(late), Ok(true)) = (frame.rest, &rendered.presented) {
                panic::catch_unwind(AssertUnwindSafe(|| {
                    rest(renderer, &alarm, late, &mut rendered);
                }))?;
            }
            Ok(rendered)
        });
        *rendered = Some(result);
        if let Err(mpsc::SendError(trip)) = back.send(trip) {
            // This happens only if the main thread let go without taking the renderer back. It
            // never does. Even so, the trip isn't dropped here, because a window's last reference
            // mustn't be.
            mem::forget(trip);
            return;
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn back_channel<T>(bound: usize) -> std::io::Result<(SyncSender<T>, Receiver<T>)> {
    Ok(mpsc::sync_channel(bound))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, SyncSender};
    use std::sync::{Arc, Mutex};
    use std::thread::ThreadId;

    use gg_renderer::MAX_PICKS;

    use super::*;
    use crate::main_loop::{hand_off, rest, take_back};
    use crate::{Context, EntityId};

    // A failure of the renderer's own, as the tests' renderer stands in for one.
    gg_diag::codes! {
        /// A frame that fails.
        TEST_FAILED = "test.failed";
    }

    /// How long the stand-in waits to go on, and a test waits for it to start.
    ///
    /// Past it, the test fails rather than hangs.
    const DEADLINE: Duration = Duration::from_secs(10);

    /// A frame that's seen copies as much as the time since the last one gives it, up to a bound. One
    /// that isn't copies more, however quick it is.
    #[test]
    fn uploads_go_by_time_while_the_view_is_seen() {
        let mib = |hidden, ms| upload_budget(hidden, Some(Duration::from_millis(ms))) >> 20;
        let seen = [0, 8, 50, 1000].map(|ms| mib(false, ms));
        assert_eq!(seen, [16, 16, 48, 64]);
        assert_eq!(upload_budget(false, None), DEFAULT_UPLOAD_BUDGET);
        assert_eq!(mib(true, 8), 128);
    }

    /// A renderer stand-in that renders nothing.
    ///
    /// A frame tags itself with its clear color's red. The tag comes back as
    /// `Rendered::drawn.draws`, and `setting` comes back in `instances`. If `failing`, frame 1
    /// skips, frame 2 fails and frame 3 panics. The answer to a pick has the pixel's column
    /// in the ID's low half and its row in the high half.
    #[derive(Default)]
    struct Fake {
        setting: usize,
        failing: bool,
        /// Told each frame's tag as it starts, then waits to be told to go on.
        started: Option<(SyncSender<usize>, Receiver<()>)>,
        /// The frames it rendered, and the thread it dropped on.
        rendered: Arc<Mutex<Vec<usize>>>,
        dropped: Probe,
        /// Leaves texture changes alone; the renderer always applies them.
        #[cfg(feature = "dev")]
        leaves_textures: bool,
    }

    impl Render for Fake {
        fn render(&mut self, frame: &mut Extracted) -> Rendered {
            let tag = frame.clear_color[0] as usize;
            if let Some((started, go)) = &self.started {
                started.send(tag).unwrap();
                go.recv_timeout(DEADLINE).expect("told to go on");
            }
            self.rendered.lock().unwrap().push(tag);
            #[cfg(feature = "dev")]
            if !self.leaves_textures {
                frame.ui.textures.0.clear();
            }
            frame.picked.clear();
            let answers = frame.picks.iter().map(|pick| {
                let [x, y] = pick.pixel.map(u64::from);
                (pick.tag, x | y << 32)
            });
            frame.picked.extend(answers);
            let presented = match tag {
                1 if self.failing => Ok(false),
                2 if self.failing => Err(Error::new(TEST_FAILED, "frame 2 fails")),
                3 if self.failing => panic!("frame 3 panics"),
                _ => Ok(true),
            };
            Rendered {
                presented,
                render: Duration::ZERO,
                wait: Duration::ZERO,
                publish: Duration::ZERO,
                drawn: DrawCounts {
                    draws: tag,
                    instances: self.setting,
                    triangles: 0,
                },
                gpu: None,
                stages: perf::StageTimes::default(),
                adapted: None,
            }
        }
    }

    #[derive(Default)]
    struct Probe(Arc<Mutex<Option<ThreadId>>>);

    impl Drop for Probe {
        fn drop(&mut self) {
            *self.0.lock().unwrap() = Some(thread::current().id());
        }
    }

    fn hand(render: &mut RenderThread<Fake>, tag: usize) {
        render.hand(|frame| frame.clear_color[0] = tag as f32);
    }

    #[test]
    fn frames_render_in_order_a_frame_behind() {
        let mut render = RenderThread::start(Fake::default()).unwrap();
        assert!(render.take().is_none(), "nothing was handed over yet");
        for tag in 0..6 {
            if tag > 0 {
                let rendered = render.take().expect("the frame before");
                assert_eq!(rendered.drawn.draws, tag - 1);
            }
            hand(&mut render, tag);
        }
        let (fake, last) = render.stop();
        assert_eq!(last.expect("the last frame").drawn.draws, 5);
        assert_eq!(*fake.rendered.lock().unwrap(), [0, 1, 2, 3, 4, 5]);
    }

    #[cfg(feature = "dev")]
    #[test]
    fn the_observed_outcome_is_reset_on_every_handoff() {
        use gg_api::FrameOutput::{Failed, Rendered, Skipped, Submitted};

        let fake = Fake {
            failing: true,
            ..Fake::default()
        };
        let mut render = RenderThread::start(fake).expect("the render thread");
        let outcome = Outcome::default();
        for (tag, expected) in [Rendered, Skipped, Failed].into_iter().enumerate() {
            outcome.submit(render.frame_mut());
            assert_eq!(outcome.read(), Submitted);
            hand(&mut render, tag);
            render.take().expect("the frame came back");
            assert_eq!(outcome.read(), expected);
        }
    }

    /// A renewed renderer publishes the view to the memory its client gave the old one.
    #[cfg(feature = "dev")]
    #[test]
    fn a_renewed_renderer_keeps_the_view_s_client() {
        let reader = gg_api::view::Reader::create(8, 4).expect("memory for the view");
        let writer = gg_api::view::Writer::open(reader.name()).expect("its writer");
        let mut render = RenderThread::start(Fake::default()).unwrap();
        hand(&mut render, 0);
        render.take();
        render.frame_mut().dev.publish = Some(Publish {
            writer,
            skip: false,
            ticks: 0,
            started: std::time::SystemTime::now(),
            failed: None,
        });
        render.renew(|_| Ok(Fake::default())).expect("renewed");
        let publish = render
            .frame()
            .dev
            .publish
            .as_ref()
            .expect("still published");
        assert_eq!(publish.writer.asked(), Some([8, 4]));
    }

    #[test]
    fn a_frame_renders_while_the_next_runs() {
        let (started, starts) = mpsc::sync_channel(1);
        let (go, goes) = mpsc::sync_channel(1);
        let fake = Fake {
            started: Some((started, goes)),
            ..Fake::default()
        };
        let mut render = RenderThread::start(fake).unwrap();
        hand(&mut render, 0);
        // Only a thread of its own renders between handing over and taking back. Rendering in
        // either call would never see `go`.
        assert_eq!(
            starts.recv_timeout(DEADLINE),
            Ok(0),
            "rendering never started"
        );
        go.send(()).unwrap();
        assert_eq!(render.take().expect("frame 0").drawn.draws, 0);
    }

    #[test]
    fn the_renderer_comes_home_between_frames() {
        let mut render = RenderThread::start(Fake::default()).unwrap();
        hand(&mut render, 0);
        assert_eq!(render.take().unwrap().drawn.instances, 0);
        // Like a window opening while it's back.
        render.renderer().setting = 1;
        hand(&mut render, 1);
        assert_eq!(render.take().unwrap().drawn.instances, 1);
        let dropped = render.renderer().dropped.0.clone();
        drop(render);
        assert_eq!(*dropped.lock().unwrap(), Some(thread::current().id()));
    }

    #[test]
    fn errors_come_back_and_panics_resume_here() {
        let fake = Fake {
            failing: true,
            ..Fake::default()
        };
        let mut render = RenderThread::start(fake).unwrap();
        hand(&mut render, 2);
        let error = render.take().unwrap().presented.unwrap_err();
        assert_eq!(error.code(), "test.failed");
        hand(&mut render, 3);
        let panic = panic::catch_unwind(AssertUnwindSafe(|| render.take()))
            .expect_err("frame 3's panic resumes as the renderer comes back");
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"frame 3 panics"));
        // Back, and dropped on this thread.
        let dropped = render.renderer().dropped.0.clone();
        drop(render);
        assert_eq!(*dropped.lock().unwrap(), Some(thread::current().id()));
    }

    /// A panic filling a frame in resumes before the handover and leaves the renderer back.
    ///
    /// The renderer can hand over again. It drops on this thread, not with the frame while dropping
    /// waits for it.
    #[test]
    fn a_panic_filling_a_frame_in_leaves_the_renderer_back() {
        let (done, finished) = mpsc::sync_channel(1);
        // On a thread of its own, so a drop waiting for a renderer that never returns fails the
        // test rather than hangs it.
        thread::spawn(move || {
            let fake = Fake::default();
            let dropped = fake.dropped.0.clone();
            let mut render = RenderThread::start(fake).unwrap();
            let filling = AssertUnwindSafe(|| render.hand(|_| panic!("filling panics")));
            let panic = panic::catch_unwind(filling).expect_err("the panic resumes");
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"filling panics"));
            hand(&mut render, 0);
            assert_eq!(render.take().expect("frame 0").drawn.draws, 0);
            drop(render);
            let here = Some(thread::current().id());
            done.send(*dropped.lock().unwrap() == here).unwrap();
        });
        assert_eq!(
            finished.recv_timeout(DEADLINE),
            Ok(true),
            "the renderer came back, to hand over again and to drop on the thread that dropped it"
        );
    }

    #[test]
    fn stopping_and_dropping_render_the_frame_handed_over_and_end_the_thread() {
        let mut render = RenderThread::start(Fake::default()).unwrap();
        hand(&mut render, 0);
        let (_, last) = render.stop();
        assert_eq!(last.expect("frame 0").drawn.draws, 0);

        let fake = Fake::default();
        let (rendered, dropped) = (fake.rendered.clone(), fake.dropped.0.clone());
        let mut render = RenderThread::start(fake).unwrap();
        hand(&mut render, 0);
        drop(render);
        assert_eq!(*rendered.lock().unwrap(), [0]);
        assert_eq!(*dropped.lock().unwrap(), Some(thread::current().id()));
    }

    /// Picks ride out with their frame, each at the view's pixel under it.
    ///
    /// Their answers come home with the frame into the context, for one frame:
    ///
    /// - At the top left pixel the stand-in answers 0 (no entity).
    /// - Inside the view it answers an entity's ID.
    /// - Outside the view or at no number, the answer is `None`.
    ///
    /// A frame asks at most as many as a frame reads back. The next frame asks again.
    #[test]
    fn picks_ride_out_with_their_frame_and_their_answers_come_home_with_it() {
        let mut render = RenderThread::start(Fake::default()).unwrap();
        let mut cx = Context::seeded(0);
        let view = Viewport {
            origin: [10, 20],
            size: [100, 50],
        };
        let pick = |cx: &mut Context, at| cx.pick(at).expect("fewer than a frame reads back");
        let corner = pick(&mut cx, [10.0, 20.9]);
        // At the view's pixel [2, 3].
        let inside = pick(&mut cx, [12.7, 23.2]);
        let outside = [
            [9.9, 30.0],
            [110.0, 30.0],
            [50.0, 19.5],
            [50.0, 70.0],
            [f64::NAN, 30.0],
        ]
        .map(|at| pick(&mut cx, at));
        hand_off(&mut render, &mut cx, view, FrameUi::default());
        assert!(cx.picked().is_empty(), "nothing has come back yet");
        let presented = take_back(&mut render, &mut cx, Duration::ZERO);
        assert_eq!(presented.expect("a frame"), Some(true));
        let mut answers = vec![(corner, None), (inside, EntityId::new(2 | 3 << 32))];
        answers.extend(outside.map(|pick| (pick, None)));
        assert_eq!(cx.picked(), answers);
        hand_off(&mut render, &mut cx, view, FrameUi::default());
        take_back(&mut render, &mut cx, Duration::ZERO).expect("a frame");
        assert!(cx.picked().is_empty(), "{:?}", cx.picked());
        for _ in 0..MAX_PICKS {
            pick(&mut cx, [50.0, 30.0]);
        }
        assert_eq!(cx.pick([50.0, 30.0]), None, "past what a frame reads back");
        hand_off(&mut render, &mut cx, view, FrameUi::default());
        assert!(cx.pick([50.0, 30.0]).is_some(), "the next frame's");
        take_back(&mut render, &mut cx, Duration::ZERO).expect("a frame");
    }

    /// A run whose threads' work is short beside its frames rests before each: the renderer is back
    /// before the next frame reads its input. How the frame rendered still comes with the take.
    #[test]
    fn a_run_with_short_work_rests_before_each_frame() {
        struct Slow(Fake);

        impl Render for Slow {
            fn render(&mut self, frame: &mut Extracted) -> Rendered {
                self.0.render(frame)
            }

            fn await_next(&mut self) -> Result<Option<Instant>> {
                thread::sleep(Duration::from_millis(20));
                Ok(Some(Instant::now()))
            }
        }

        let mut render = RenderThread::start(Slow(Fake::default())).unwrap();
        let mut cx = Context::seeded(0);
        cx.frame.pace.may_rest = true;
        let view = Viewport {
            origin: [0, 0],
            size: [16, 16],
        };
        // Frames that a busy machine makes long put the rest off.
        let mut rested = 0;
        for _ in 0..5000 {
            cx.frame.pace.starts(Duration::from_millis(20));
            let presented = take_back(&mut render, &mut cx, Duration::ZERO);
            assert!(matches!(presented, Ok(None | Some(true))), "{presented:?}");
            hand_off(&mut render, &mut cx, view, FrameUi::default());
            rest(&mut render, &mut cx);
            if render.home.is_some() {
                rested += 1;
                let rendered = render.early.as_ref().expect("how it went is kept");
                let rendered = rendered.as_ref().expect("no panic");
                assert!(rendered.wait >= Duration::from_millis(20));
            }
            if rested == 4 {
                return;
            }
        }
        panic!("{rested} frames rested");
    }

    /// A run logs `engine.loaded` once: when a frame comes back after the layers attached and
    /// nothing is on its way to the GPU, not before.
    #[test]
    fn a_run_logs_that_it_has_loaded_once_its_layers_have_attached() {
        let logged = crate::testing::logged();
        let mut render = RenderThread::start(Fake::default()).unwrap();
        let mut cx = Context::seeded(0);
        cx.run.load_started = Some(Instant::now());
        let view = Viewport {
            origin: [0, 0],
            size: [16, 16],
        };
        let mut frames = |cx: &mut Context, count: usize| {
            for _ in 0..count {
                hand_off(&mut render, cx, view, FrameUi::default());
                take_back(&mut render, cx, Duration::ZERO).expect("a frame");
            }
            let codes = logged.codes.try_iter();
            codes.filter(|code| code == "engine.loaded").count()
        };
        assert_eq!(frames(&mut cx, 2), 0, "before the layers attach");
        crate::layer::Stack::default()
            .attach(&mut cx)
            .expect("loaded");
        assert_eq!(frames(&mut cx, 1), 1);
        assert_eq!(frames(&mut cx, 2), 0, "once");
    }

    #[cfg(feature = "dev")]
    fn change() -> TextureChanges {
        let mut changes = TextureChanges::default();
        changes.0.free.insert(egui::TextureId::Managed(1));
        changes
    }

    #[cfg(feature = "dev")]
    #[test]
    fn no_texture_change_is_dropped_unapplied() {
        let fake = || Fake {
            leaves_textures: true,
            failing: true,
            ..Fake::default()
        };
        let changed = |render: &mut RenderThread<Fake>, tag| {
            render.hand(|frame| {
                frame.clear_color[0] = tag as f32;
                frame.ui.textures = change();
            });
        };
        // egui's assert fails a debug test as the changes drop, on each way a run ends.
        let mut render = RenderThread::start(fake()).unwrap();
        changed(&mut render, 0);
        drop(render.stop());
        let mut render = RenderThread::start(fake()).unwrap();
        changed(&mut render, 0);
        drop(render);
        let mut render = RenderThread::start(fake()).unwrap();
        changed(&mut render, 2);
        assert!(render.take().unwrap().presented.is_err());
        drop(render);
        let mut render = RenderThread::start(fake()).unwrap();
        changed(&mut render, 3);
        let panicked = panic::catch_unwind(AssertUnwindSafe(|| render.take()));
        assert!(panicked.is_err());
        drop(render);
        // A frame that isn't handed over.
        drop(change());
    }
}
