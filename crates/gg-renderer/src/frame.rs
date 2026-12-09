//! A frame: which passes it runs, planned into its render graph, and their recording.

use std::iter;
use std::time::Duration;

use gg_core::math::{Mat4, Vec2, Vec3, Vec4};
use gg_core::{Error, Result, label};
use gg_gpu::{
    ColorImage, Format, Frame, Frames, ImageId, PassId, RenderPass, Target, Texture as GpuTexture,
    TextureFormat,
};
use tracing::warn;

use crate::ao::AoPass;
use crate::atmosphere::AtmospherePass;
use crate::bloom::BloomPass;
use crate::cluster::{ClusterPlan, Lighting};
use crate::depth_of_field::DepthOfFieldPass;
use crate::display::OutputLight;
use crate::egui_frame::{EguiFrame, UiPass};
use crate::exposure::ExposurePass;
use crate::fog::FogPass;
use crate::lens::LensPass;
use crate::mesh::{CullPlan, MeshPass};
use crate::motion_blur::MotionBlurPass;
use crate::particles::{ParticlePass, ParticlePlan};
use crate::pick::Picks;
use crate::reflections::ReflectionPass;
use crate::shadow::{self, CASCADES, Cascades};
use crate::skin::{SkinPlan, Skinning};
use crate::sky::{SkyData, SkyPass, Source};
use crate::smaa::SmaaPass;
use crate::taa::TaaPass;
use crate::tonemap::{Look, TonemapPass};
use crate::trace::{self, TracePass};
use crate::upscale::{self, UpscalePass};
use crate::view::{OutlinePass, OutlinePlan, View, ViewPass};
use crate::view_blur::ViewBlurPass;
use crate::view_mode::ViewModePass;
use crate::{
    AmbientOcclusion, Antialiasing, DrawCounts, Fog, Hdr, ImagePlacement, OFFSCREEN, Outline,
    Output, Pixels, Projection, Reflections, RenderData, RenderLight, RenderLightKind, Renderer,
    ViewMode, Viewport, ao, atmosphere, bloom, codes, depth_of_field, exposure, fog, lens, mesh,
    motion_blur, reflections, sky, smaa, taa, view_blur, view_mode,
};

mod plan;
mod record;

/// Warns that the view shows image `name`, unless the frame makes it (`found`).
///
/// `missing` names the last image warned of. So the function warns once while frames go on asking
/// for the same image.
fn show_missing(missing: &mut Option<String>, name: &str, found: bool) {
    if found {
        *missing = None;
    } else if missing.as_deref() != Some(name) {
        warn!(
            code = codes::RENDERER_NO_IMAGE.as_str(),
            image = name,
            "the view shows image {name:?}, which the frame doesn't make, as black"
        );
        *missing = Some(name.to_owned());
    }
}

/// The most bytes a frame takes of its arena for what the world can grow, and 1 MiB for the rest.
///
/// That is the scene's changes and the texture writes. If the frame renders the view or shows a
/// kept one (`shows_view`), it's also the draws' and the canvas's arrays, the skins' joints, the
/// lights and the emitters. If it renders the `view`, the culling's runs too. A frame that shows a
/// kept view takes less, but leaves the room to the one that draws it again.
fn arena_bytes(
    data: &RenderData<'_>,
    view: Option<&ViewPasses>,
    shows_view: bool,
    meshes: &MeshPass,
    lighting: &Lighting,
    particles: &ParticlePass,
) -> u64 {
    let aligned = |bytes: usize| (bytes as u64).next_multiple_of(16);
    let mut bytes = meshes.upload_bytes(data.uploads) + (1 << 20);
    if shows_view {
        for draws in [data.draws, data.canvas] {
            bytes += aligned(size_of_val(draws.transforms.as_slice()))
                + aligned(size_of_val(draws.ids.as_slice()))
                + aligned(draws.params.len());
        }
        bytes += aligned(size_of_val(data.draws.joints.as_slice()))
            + aligned(size_of_val(lighting.lights()))
            + particles.upload_bytes();
    }
    if let Some(view) = view {
        bytes += (view.before.cull.as_ref()).map_or(0, CullPlan::upload_bytes);
    }
    bytes
}

/// How long a skipped frame pauses before it returns: about a 60 Hz display's frame.
///
/// A skipped frame presents nothing, so no display paces a run of them. Without the pause, the
/// loop would spin, trying the allocations that failed each time round.
const SKIPPED_PAUSE: Duration = Duration::from_millis(16);

/// Skips frame `number`, which GPU memory had no room for before it acquired anything: returns
/// `false`, as for a frame with nothing to render into, after [`SKIPPED_PAUSE`]. Any other
/// `error` passes.
///
/// It warns `renderer.frame_skipped` once for each run of skipped frames, counted in `skips`. Past
/// `most` in a row, `error` passes too ([`most_skipped`](crate::Settings::most_skipped)). It
/// [settles](Frames::settle) the frames, so what was let go of since the last frame, such as
/// TAA's history at a resize, is freed before the next frame tries again. `particles` are there if
/// the frame planned them.
fn skipped(
    frames: &mut Frames,
    skips: &mut u32,
    most: Option<u32>,
    particles: Option<&mut ParticlePass>,
    number: u64,
    error: Error,
) -> Result<bool> {
    if error.code() != gg_gpu::codes::GPU_OUT_OF_MEMORY || frames.failed() {
        return Err(error);
    }
    frames.settle()?;
    if most.is_some_and(|most| *skips >= most) {
        let message = format!("GPU memory had no room for a frame after {skips} skipped: {error}");
        return Err(error.with_message(message));
    }
    if *skips == 0 {
        warn!(
            code = codes::RENDERER_FRAME_SKIPPED.as_str(),
            frame = number,
            "Frame {number} doesn't fit in GPU memory, so it's skipped: {error:#}. The window keeps \
             its last image. Later frames that don't fit aren't warned of until one fits"
        );
    }
    *skips = skips.saturating_add(1);
    // The births the frame planned aren't written, and the pool keeps its name from before.
    if let Some(particles) = particles {
        particles.skipped();
    }
    let _zone = gg_core::zone!("skipped frame's pause");
    std::thread::sleep(SKIPPED_PAUSE);
    Ok(false)
}

/// Maps the canvas's space ([`RenderData::canvas`]) of a view `size` pixels across and down to
/// Vulkan's clip space, Y down.
///
/// Every point lands at the near plane, where reversed depth is 1, so every depth test passes.
pub(crate) fn canvas_projection(size: [u32; 2]) -> Mat4 {
    let [width, height] = size.map(|side| side as f32);
    Mat4::from_cols(
        Vec4::new(2.0 / width, 0.0, 0.0, 0.0),
        Vec4::new(0.0, -2.0 / height, 0.0, 0.0),
        Vec4::ZERO,
        Vec4::new(-1.0, 1.0, 1.0, 1.0),
    )
}

/// The game's view's images and passes in a frame's graph, by stage.
struct ViewPasses {
    before: Before,
    drawn: Drawn,
    post: Post,
    finish: Finish,
}

/// The passes of a view that shows the blurred colors an earlier frame left
/// ([`kept_view`](crate::kept_view)).
struct KeptPasses {
    canvas: Option<Canvas>,
    finish: Finish,
}

/// What comes before the view's first pass.
struct Before {
    skin: Option<SkinPlan>,
    particles: Option<ParticlePlan>,
    /// Culls the view's opaque runs and the shadows' casters.
    cull: Option<CullPlan>,
    clusters: Option<ClusterPlan>,
    shadows: Option<ShadowPasses>,
}

/// The view's draws and the images they draw into, at the size it renders at.
struct Drawn {
    /// What the view draws into, in HDR.
    hdr: ImageId,
    ids: ImageId,
    /// How far what's opaque in the view moved in the world since the frame before.
    motion: ImageId,
    depth: ImageId,
    /// Draws what the culling's first pass keeps, or everything if nothing is culled. It draws into
    /// the visibility buffer if there is one.
    first: PassId,
    /// Draws the rest over the first pass's draws, if the frame culls. It draws into the visibility
    /// buffer if there is one.
    second: Option<PassId>,
    /// Shades the view from its visibility buffer, if it has one, and draws the rest over that.
    shaded: Option<ShadedPasses>,
    /// Ambient occlusion and reflections, if it has either.
    early: Option<EarlyPasses>,
    /// Fogs what's opaque, then draws what blends over it.
    fog: Option<FogPasses>,
}

/// The passes after the view's draws, in [`RenderData`]'s order, and the canvas.
struct Post {
    taa: Option<taa::Plan>,
    smaa: Option<smaa::Plan>,
    /// Keeps the view's colors, drawn and antialiased, for the next frame's reflections.
    keep: Option<reflections::Keep>,
    /// Meters the view, if its exposure adapts.
    exposure: Option<exposure::Plan>,
    focus: Option<depth_of_field::Plan>,
    blur: Option<motion_blur::Plan>,
    /// Blooms and grades the view, if it does either.
    bloom: Option<bloom::Plan>,
    lens: Option<lens::Plan>,
    /// Blurs the view under its canvas, if it's blurred.
    defocus: Option<view_blur::Plan>,
    /// Upscales the view to its own size, if it renders below that size.
    upscale: Option<Upscale>,
    /// Draws the canvas, if it has draws.
    canvas: Option<Canvas>,
}

/// The canvas's pass, at the view's own size.
///
/// It draws into colors of its own, which the view's tonemapping lays over the tonemapped view. So
/// the canvas shows its colors as given, whatever the tonemapper. It draws its IDs into the view's,
/// for picks. It tests no depth.
struct Canvas {
    pass: PassId,
    /// Linear RGB, to be added to the share of the view that shows through, which is their alpha
    /// ([`Blend::Through`](gg_gpu::Blend::Through)).
    colors: ImageId,
}

/// What the view shows, at its own size.
struct Finish {
    /// Shows an image the frame makes in the view's place, or black for paths traced without ray
    /// queries.
    view_mode: Option<view_mode::Plan>,
    /// Traces paths in the view's place.
    trace: Option<trace::Plan>,
    /// What the tonemapping samples: the view after all its passes, or an image shown in its
    /// place.
    shown: ImageId,
    /// The canvas's colors, laid over `shown` as it's tonemapped, unless an image or paths traced
    /// show in the view's place.
    canvas: Option<ImageId>,
    look: Look,
    /// What the view shows, tonemapped in 8-bit sRGB, and the pass tonemapping it, if the frame
    /// keeps it ([`Viewing::sdr_kept`]).
    sdr: Option<(ImageId, PassId)>,
    /// The same in floats, for an HDR output ([`Viewing::hdr_kept`]).
    hdr: Option<(ImageId, PassId)>,
    /// The one of those that the frame's pass shows. Otherwise the frame's pass tonemaps the view
    /// as it draws it.
    kept: Option<ImageId>,
    read_ids: Option<PassId>,
    outline: Option<OutlinePlan>,
    read_view: Option<PassId>,
}

impl Finish {
    /// The images the frame's pass samples to show the view.
    fn shows(&self) -> impl Iterator<Item = ImageId> + use<> {
        let shown = match self.kept {
            Some(image) => [Some(image), None],
            None => [Some(self.shown), self.canvas],
        };
        shown.into_iter().flatten()
    }

    /// How the frame's pass shows the view.
    fn shown_as(&self) -> Shown {
        match self.kept {
            Some(image) => Shown::Image(image),
            None => Shown::Tonemapped(Tonemapped {
                colors: self.shown,
                canvas: self.canvas,
                look: self.look,
            }),
        }
    }
}

/// The game's view's upscaling to its own size, in a frame's graph: the pass, the colors it
/// samples, with the IDs if something reads them, and the colors and IDs it draws.
struct Upscale {
    pass: PassId,
    sampled: (ImageId, Option<ImageId>),
    colors: ImageId,
    ids: ImageId,
}

/// The game's view's visibility buffer, in a frame's graph. The culled runs of the opaque and
/// masked model shaders draw into it by their meshlets, in the view's two passes. A compute pass
/// then shades the view from it, and the pass after draws everything else: the sky, culled runs
/// drawn otherwise and what blends.
struct ShadedPasses {
    visibility: ImageId,
    shade: PassId,
    rest: PassId,
}

/// The game's view's ambient occlusion and reflections, in a frame's graph. They need the depth of
/// what's opaque before any of it shades.
///
/// - With a visibility buffer, which has its draws' depth, the culled runs drawn otherwise draw
///   only their depth into an image of their own, if any such runs may be drawn.
/// - When reflecting, a compute pass finds the visibility buffer's normals, as its shading turns
///   them. The depth-only runs draw their normals where they're nearest. The rays are traced about
///   these normals.
/// - When reflecting, the culled runs draw the depth of their far sides
///   ([`Way::BackFaces`](crate::mesh::Way::BackFaces)).
/// - Without a visibility buffer, the view's two passes draw only every culled run's depth, and a
///   pass after draws the view shaded.
struct EarlyPasses {
    depth: Option<PassId>,
    normals: Option<(PassId, ImageId)>,
    drawn_normals: Option<(PassId, ImageId)>,
    back: Option<(PassId, ImageId)>,
    ao: Option<ao::Plan>,
    reflections: Option<reflections::Plan>,
    view: Option<PassId>,
}

impl EarlyPasses {
    /// What the view's shading passes sample: the ambient occlusion and reflections the view has.
    fn sampled(&self) -> [Option<ImageId>; 3] {
        let reflected = (self.reflections.as_ref()).map(reflections::Plan::sampled);
        let [colors, surfaces] = [0, 1].map(|i| reflected.map(|images| images[i]));
        [self.ao.as_ref().map(ao::Plan::image), colors, surfaces]
    }
}

/// The game's view's fog, in a frame's graph.
///
/// A pass fogs what's opaque, the sky or clear color included, from the view's depth. A pass after
/// it draws what blends. What blends fogs
/// itself, because a pass over the colors would fog it as though it were as far as what's behind
/// it.
struct FogPasses {
    plan: fog::Plan,
    blended: PassId,
}

/// The shadows' cascades, fitted to the view, their maps and the passes drawing them, before the
/// view's pass samples them.
struct ShadowPasses {
    cascades: Cascades,
    maps: [ImageId; CASCADES],
    passes: [PassId; CASCADES],
}

/// What the frame shows as the game's view: an image of its graph's, a texture by index, or the
/// view's colors, tonemapped as they're drawn.
enum Shown {
    Image(ImageId),
    /// A texture, placed within the view.
    Texture(u32, ImagePlacement),
    Tonemapped(Tonemapped),
}

/// The view's colors and canvas, as the frame's pass tonemaps them.
struct Tonemapped {
    colors: ImageId,
    canvas: Option<ImageId>,
    look: Look,
}

/// What a frame decided about the game's view before planning its passes. Each field is the local
/// of the same name in [`Renderer::render_frame`].
#[derive(Clone, Copy)]
struct Viewing<'a> {
    /// What the view renders at before upscaling: `view_size` by the render scale.
    size: [u32; 2],
    /// The view's own size, which the canvas, outline and picks take.
    view_size: [u32; 2],
    /// Whether `size` is below `view_size`, so the view is upscaled before its canvas.
    upscaled: bool,
    /// Whether a pass after the canvas reads the view's IDs: the picks', the outline's or a view
    /// mode's.
    ids_read: bool,
    /// Whether the frame reads picks, because some wait.
    picks_read: bool,
    /// The frame's number less the frames that showed a kept view. What accumulates over frames
    /// goes by it, as if those frames weren't between.
    number: u64,
    unjittered: Mat4,
    view_projection: Mat4,
    jitter: Vec2,
    antialiased: bool,
    smaa: bool,
    image_shown: Option<&'a str>,
    /// Whether the view shows paths traced: `Some(true)` on a device with ray queries.
    path_traced: Option<bool>,
    atmosphere: Option<atmosphere::Seen>,
    shining: &'a [RenderLight],
    sky: Option<(Source, f32)>,
    tables: &'a Option<atmosphere::Plan>,
    plan: &'a Option<sky::Plan>,
    held: Option<SkyData>,
    fogged: bool,
    visibility_buffer: bool,
    occluded: Option<AmbientOcclusion>,
    occluded_against: Option<Mat4>,
    occlusion_size: [u32; 2],
    reflected: Option<Reflections>,
    traced: Option<(Reflections, (Mat4, f32))>,
    resolved: usize,
    reflections_first: usize,
    occlusion_first: usize,
    /// What the frame's output shows.
    light: OutputLight,
    /// Whether the frame keeps the view tonemapped in 8-bit sRGB: for a read back, and for an SDR
    /// output's outline, or UI that paints the view among its shapes.
    sdr_kept: bool,
    /// Whether the frame keeps the view tonemapped in floats: for an HDR output's outline, or UI
    /// that paints the view.
    hdr_kept: bool,
}

/// The renderer's passes that record the game's view.
///
/// They're borrowed apart from the renderer's frames, graph and targets, because the frame being
/// recorded holds those.
struct Recorder<'a> {
    meshes: &'a mut MeshPass,
    bloom: &'a BloomPass,
    tonemap: &'a TonemapPass,
    outline: &'a OutlinePass,
    fog: &'a FogPass,
    taa: &'a mut TaaPass,
    smaa: &'a Option<SmaaPass>,
    upscale: &'a Option<UpscalePass>,
    view_mode: &'a Option<ViewModePass>,
    trace: &'a mut Option<TracePass>,
    sky: &'a Option<SkyPass>,
    atmosphere: &'a Option<AtmospherePass>,
    view_read: &'a mut u64,
    picks: &'a mut Picks,
    lighting: &'a Lighting,
    skinning: &'a Skinning,
    particles: &'a mut ParticlePass,
    ao: &'a AoPass,
    reflections: &'a ReflectionPass,
    exposure: &'a ExposurePass,
    depth_of_field: &'a DepthOfFieldPass,
    motion_blur: &'a mut MotionBlurPass,
    lens: &'a LensPass,
    view_blur: &'a ViewBlurPass,
}

/// The frame's lights: `lights`, or, under an atmosphere, its sun dimmed by the air toward the
/// viewer, or the image sky's sun in place of the directional lights. `sunlit` holds them when
/// they aren't `lights`.
fn shining<'a>(
    sunlit: &'a mut Vec<RenderLight>,
    lights: &'a [RenderLight],
    atmosphere: Option<&atmosphere::Seen>,
    image_sun: Option<RenderLight>,
) -> &'a [RenderLight] {
    match (atmosphere, image_sun) {
        (Some(seen), _) if seen.dims() => {
            sunlit.clear();
            sunlit.extend_from_slice(lights);
            seen.dim(sunlit);
            &sunlit[..]
        }
        (_, Some(sun)) => {
            sunlit.clear();
            sunlit.push(sun);
            let others = (lights.iter()).filter(|light| light.kind != RenderLightKind::Directional);
            sunlit.extend(others);
            &sunlit[..]
        }
        _ => lights,
    }
}

/// What the view shows besides paths traced or an image: whether it shows one, and how many
/// samples a pixel paths take.
struct Modes<'a> {
    image_shown: Option<&'a str>,
    samples: Option<u32>,
    /// Whether the view shows paths traced: `Some(true)` on a device with ray queries.
    path_traced: Option<bool>,
}

/// Ambient occlusion and reflections, as a frame takes them: see [`Viewing`]'s fields of the same
/// names.
struct Effects {
    occluded: Option<AmbientOcclusion>,
    occlusion_size: [u32; 2],
    occluded_against: Option<Mat4>,
    reflected: Option<Reflections>,
    traced: Option<(Reflections, (Mat4, f32))>,
}

/// Records the atmosphere's tables, if the frame shows an atmosphere, and the sky's prefiltering,
/// if the frame `plan`s it. Returns where the atmosphere's data is: the sky's draw and cube read
/// that data too.
fn record_sky(
    frame: &mut Frame<'_>,
    tables: &Option<atmosphere::Plan>,
    plan: &Option<sky::Plan>,
    atmosphere: &Option<AtmospherePass>,
    sky: &Option<SkyPass>,
) -> Result<Option<u64>> {
    let made = || atmosphere.as_ref().expect("made for an atmosphere to show");
    let air = match tables {
        Some(tables) => Some(made().record(frame, tables)?),
        None => None,
    };
    if let Some(plan) = plan {
        let pass = sky.as_ref().expect("made for a sky to show");
        match (tables, air) {
            (Some(tables), Some(air)) => made().cube(frame, plan, tables, air),
            _ => pass.image_to_cube(frame, plan)?,
        }
        pass.prefilter(frame, plan);
    }
    Ok(air)
}

/// The renderer's parts that draw the frame's own passes: the view and the UI into the output, and
/// the UI into the other windows.
struct Presenter<'a> {
    /// What the output shows. The other windows show SDR.
    light: OutputLight,
    ui: &'a mut UiPass,
    view: &'a ViewPass,
    tonemap: &'a TonemapPass,
    window_keys: &'a [u64],
    window_passes: &'a [PassId],
}

impl Presenter<'_> {
    /// Records `pass`: the view's `shown` at `viewport`'s origin, then `ui` over it. Then records
    /// the other `windows`' UI. Frees the UI's textures that the frame no longer draws.
    ///
    /// The view draws under the whole UI, unless the UI paints the view among its own shapes.
    fn present(
        self,
        frame: &mut Frame<'_>,
        pass: PassId,
        shown: Option<(Shown, [u32; 2])>,
        viewport: Viewport,
        ui: Option<&EguiFrame<'_>>,
        windows: &[(u64, EguiFrame<'_>)],
    ) -> Result<()> {
        let mut pass = (frame.render(pass)).expect("a frame's first target has an image");
        let painted = ui.is_some_and(EguiFrame::draws_view);
        let view = match shown {
            Some((Shown::Tonemapped(shown), size)) => {
                let viewport = Some(Viewport { size, ..viewport });
                pass.begin_label(c"view");
                let colors = pass.sampled(shown.colors);
                let canvas = shown.canvas.map(|canvas| pass.sampled(canvas));
                let (look, light) = (shown.look, self.light);
                (self.tonemap).draw(&mut pass, viewport, colors, canvas, look, light);
                pass.end_label();
                None
            }
            Some((shown, size)) => {
                let (image, placed) = match shown {
                    Shown::Image(image) => (pass.sampled(image), ImagePlacement::whole(size)),
                    Shown::Texture(index, placed) => (index, placed),
                    Shown::Tonemapped(_) => unreachable!("drawn above"),
                };
                let view = View {
                    pass: self.view,
                    image,
                    size,
                    placed,
                };
                if !painted {
                    view.draw(&mut pass, viewport.origin, self.light, None);
                }
                Some(view)
            }
            None => None,
        };
        if let Some(ui) = ui {
            pass.begin_label(c"ui");
            (self.ui).draw(&mut pass, ui, self.light, view.as_ref())?;
            pass.end_label();
        }
        drop(pass);
        let drawn = (self.window_keys.iter())
            .filter_map(|key| windows.iter().find(|(drawn, _)| drawn == key));
        for (&window, (_, ui)) in self.window_passes.iter().zip(drawn) {
            // The view shows only in the main window.
            if let Some(mut pass) = frame.render(window) {
                self.ui.draw(&mut pass, ui, OutputLight::SDR, None)?;
            }
        }
        self.ui.free_textures();
        Ok(())
    }
}

impl Renderer {
    pub(super) fn render_frame(
        &mut self,
        data: RenderData<'_>,
        mut ui: Option<EguiFrame<'_>>,
        windows: &mut [(u64, EguiFrame<'_>)],
    ) -> Result<bool> {
        let _zone = gg_core::zone!();
        let data = view_mode::adjusted(data);
        // Only the atmosphere reads the viewpoint's altitude, which is the world's.
        let altitude = data.viewpoint;
        let data = self.rebased(data);
        // egui sends each texture change once, so changes wait for a frame that renders.
        for (_, window) in windows.iter_mut() {
            self.ui.queue(window);
        }
        if let Some(ui) = &mut ui {
            self.ui.queue(ui);
        }
        let ui = ui.as_ref();
        // The frame about to begin. One with nothing to render into begins none, and the next has
        // the same number.
        let number = self.frames.submitted() + 1;
        let drawing = number - self.kept_view.shown();
        // This runs before the frame begins, because a failure after would present it unrendered.
        let changed = self.meshes.add_shaders(data.uploads, number)?
            || !data.uploads.is_empty()
            || !self.meshes.streaming().is_empty();
        let settled = self.kept_view.settled(&data, changed);
        self.capped.warn(data.draws, data.canvas);
        // Every frame, rendered or not, so a viewpoint that can't project always panics. A view
        // without an area draws nothing, so its aspect ratio doesn't matter.
        let [width, height] = data.viewport.size;
        let unjittered = data.viewpoint.view_projection(data.viewport.aspect());
        // A view without an area renders nothing. Neither does a view showing pixels, or one kept
        // from an earlier frame.
        let has_view = width > 0 && height > 0;
        let (pixels, pixels_shown) = self.pixels_of(&data, has_view)?;
        // What the view renders at before it's upscaled to its own size.
        let rendered = upscale::rendered(data.viewport.size, data.render_scale);
        let scaled = rendered != data.viewport.size;
        let picks_read = data.read_picks && self.picks.wait();
        let ids_read = picks_read
            || data.outline.as_ref().is_some_and(Outline::shows)
            || data.view_mode.is_some()
            || data.list_images;
        let shows_kept = settled
            && !ids_read
            && !data.canvas.has_lit_sprites()
            && (self.frames).holds(plan::blurred_view(scaled), data.viewport.size);
        let renders_view = has_view && pixels.is_none() && !shows_kept;
        let upscaled = renders_view && scaled;
        if upscaled && self.upscale.is_none() {
            self.upscale = Some(UpscalePass::new(&self.device)?);
        }
        // Antialiased temporally, the view except its canvas is drawn off by the frame's offset,
        // and culled as drawn. Antialiased by SMAA, the view is drawn as it is.
        let antialiased = renders_view && data.antialiasing == Antialiasing::Taa;
        let smaa = renders_view && data.antialiasing == Antialiasing::Smaa;
        if smaa && self.smaa.is_none() {
            self.smaa = Some(SmaaPass::new(&self.device)?);
        }
        let modes = self.modes(&data, renders_view)?;
        // A frame rendering the view without antialiasing lets TAA's history go, as AO's and
        // reflections' below. History made again, or let go, holds none of the frame before. A
        // frame that doesn't begin leaves its number to the next, so TAA forgets that frame here.
        let (jitter, view_projection) = if antialiased {
            if self.history.prepare(&self.device, rendered)? {
                self.taa.forget();
            }
            let jitter = taa::normalized(self.taa.offset(), rendered);
            (jitter, taa::jitter(jitter) * unjittered)
        } else {
            if renders_view {
                self.history.release();
                self.taa.forget();
            }
            (Vec2::ZERO, unjittered)
        };
        // Where the OS says what the display shows now, highlights roll off to that.
        let peak = self.display_peak();
        let hdr = (data.display.hdr).map(|hdr| hdr.with_peak(peak.unwrap_or(hdr.peak)));
        match &mut self.output {
            // What the swapchain presents from here on is what the frame's pipelines are made for.
            Output::Window(swapchain) => swapchain.set_hdr(hdr.map(Hdr::light)),
            Output::Offscreen(image, size, space) => {
                if image.size() != *size || image.color_space() != *space {
                    let [width, height] = *size;
                    let device = &self.device;
                    *image = ColorImage::in_color_space(device, width, height, *space, OFFSCREEN)?;
                }
            }
        }
        let light = OutputLight::new(self.output.color_space(), hdr);
        // The view's tonemapped image is kept only for what reads it after the tonemapping: the
        // outline, a read back, and a UI painting the view among its shapes. Otherwise the frame
        // pass tonemaps the view as it draws it. An HDR output shows the image in floats. A read
        // back is SDR's, so there it has an image of its own, and what's shown stays HDR.
        let composed = data.outline.as_ref().is_some_and(Outline::shows)
            || ui.is_some_and(EguiFrame::draws_view);
        let hdr_kept = composed && light.hdr();
        let sdr_kept = data.read_view || (composed && !light.hdr());
        let format = self.output.format();
        self.tonemap.prepare(format)?;
        self.view.prepare(format)?;
        if hdr_kept {
            self.tonemap.prepare(Format::HDR)?;
            self.outline.prepare(Format::HDR)?;
        }
        // The atmosphere shown in place of an image sky, if any.
        let atmosphere = (data.atmosphere.filter(|_| renders_view))
            .map(|atmosphere| atmosphere::Seen::new(atmosphere, data.lights, &altitude));
        // What the sky's light is prefiltered from, and what a texel of 1 stands for. The source is
        // the atmosphere, for a sun of illuminance 1, or the image sky while its slot shows its own
        // image. The image sky comes with that image's size and how many times the slot has
        // changed image.
        let sky = match &atmosphere {
            Some(seen) => Some((Source::Atmosphere(seen.lit()), seen.illuminance())),
            None => data.sky.filter(|_| renders_view).and_then(|sky| {
                let (size, shown) = self.meshes.texture_shown(sky.texture)?;
                Some((Source::Image { sky, size, shown }, sky.luminance))
            }),
        };
        if sky.is_some() && self.sky.is_none() {
            self.sky = Some(SkyPass::new(&self.device)?);
        }
        if atmosphere.is_some() && self.atmosphere.is_none() {
            self.atmosphere = Some(AtmospherePass::new(&self.device)?);
        } else if atmosphere.is_none() && renders_view {
            self.atmosphere_tables.forget();
        }
        let effects = self.effects(&data, renders_view, sky.is_some(), rendered, drawing)?;
        // The image sky's sun, once read back, shadows as far as the brightest directional light
        // would.
        let image_sun = sky.and_then(|(source, luminance)| {
            let reach = shadow::caster(data.lights).map(|(_, _, distance)| distance);
            Some(self.sky_sun.of(&source)?.light(luminance, reach))
        });
        let shining = shining(
            &mut self.sunlit,
            data.lights,
            atmosphere.as_ref(),
            image_sun,
        );
        if renders_view {
            // Shadows are cast from the lights as they shine, an image sky's sun among them. Under
            // a risen atmosphere they're cast from the lights before dimming instead. So the
            // atmosphere's sun casts shadows while it's up, however dim, and none once it's set.
            // Both lists hold the same lights in one order, so the caster's index is the same.
            let casters = match &atmosphere {
                Some(seen) if !seen.set() => data.lights,
                _ => shining,
            };
            let caster = shadow::caster(casters);
            self.lighting.order(shining, caster, &data.viewpoint);
        } else if !shows_kept {
            // The pool goes undeclared, so the graph lets go of it, unless the graph holds it.
            self.particles.forget();
        }
        // The UI's pipelines wait for a UI to draw, because most runs of a game draw none.
        if let Some(ui) = ui {
            self.ui.prepare(format, ui)?;
        }
        for (key, swapchain) in self.window_keys.iter().zip(&self.windows) {
            if let Some((_, window)) = windows.iter().find(|(drawn, _)| drawn == key) {
                self.ui.prepare(swapchain.format(), window)?;
            }
        }
        // The frame's passes. The view's images are its own, at its size, so it never shows
        // stretched. A resizing drag makes them again every frame, in the blocks they fit, or in
        // new ones as they grow. Growing them in steps and rendering into part of them would avoid
        // that.
        let has_ui = |key: &u64| windows.iter().any(|(drawn, _)| drawn == key);
        let windows_drawn = self.window_keys.iter().filter(|key| has_ui(key)).count();
        let graph = &mut self.graph;
        if data.list_images {
            self.images.clear();
        }
        graph.clear();
        let output = graph.target(0);
        let size = data.viewport.size;
        // The antialiasing's resolve images are the targets after the windows'.
        let resolved = 1 + windows_drawn;
        let resolves = if antialiased { taa::TARGETS } else { 0 };
        // The reflections' images are the targets after those, then the ambient occlusion's
        // history's.
        let reflections_first = resolved + resolves;
        let reflects = if effects.reflected.is_some() { 3 } else { 0 };
        let occlusion_first = reflections_first + reflects;
        let occludes = if effects.occluded.is_some() { 2 } else { 0 };
        // First come the atmosphere's tables, if the frame shows an atmosphere. The view samples
        // the tables, and the sky's cube is made from them. They're the targets after the
        // occlusion's history's.
        let tables_first = occlusion_first + occludes;
        let tables = match &atmosphere {
            Some(seen) => {
                let ways = data.viewpoint.ways_from_clip(data.viewport.aspect());
                let air = seen.data(ways);
                let tables = &mut self.atmosphere_tables;
                Some(tables.plan(&self.device, graph, tables_first, air)?)
            }
            None => None,
        };
        let tabled = if tables.is_some() { 4 } else { 0 };
        // Then comes the sky's prefiltering, in the first frame to render the view since a change.
        // The change is the sky's texture coming to show its image, or the sky turning. For the
        // atmosphere, it's the sun turning, or the viewer rising or falling past what the light
        // holds. The prefiltering's images are the targets after those. Other frames reuse the
        // light.
        let plan = match sky {
            Some((source, _)) if !self.sky_light.holds(&source) => {
                let first = tables_first + tabled;
                let sampled = tables.as_ref().map(atmosphere::Plan::sky_view);
                let sky_light = &mut self.sky_light;
                Some(sky_light.plan(&self.device, graph, first, source, sampled)?)
            }
            _ => None,
        };
        let held = match (sky, &plan) {
            (Some((source, luminance)), None) => self.sky_light.data(&source, luminance),
            _ => None,
        };
        let viewing = Viewing {
            size: rendered,
            view_size: size,
            upscaled,
            ids_read,
            picks_read,
            number: drawing,
            unjittered,
            view_projection,
            jitter,
            antialiased,
            smaa,
            image_shown: modes.image_shown,
            path_traced: modes.path_traced,
            atmosphere,
            shining,
            sky,
            tables: &tables,
            plan: &plan,
            held,
            fogged: data.fog.is_some_and(|fog| fog.shows()),
            visibility_buffer: self.visibility_buffer,
            occluded: effects.occluded,
            occluded_against: effects.occluded_against,
            occlusion_size: effects.occlusion_size,
            reflected: effects.reflected,
            traced: effects.traced,
            resolved,
            reflections_first,
            occlusion_first,
            light,
            sdr_kept,
            hdr_kept,
        };
        let view = renders_view.then(|| {
            plan::plan_view(
                graph,
                &self.meshes,
                &mut self.skinning,
                &mut self.particles,
                &self.lighting,
                &self.taa,
                &mut self.missing,
                &mut self.images,
                &data,
                &viewing,
            )
        });
        let kept_view =
            shows_kept.then(|| plan::plan_kept(graph, &mut self.missing, &data, &viewing, scaled));
        let clear = light.cleared(data.clear_color);
        let mut frame_pass = graph.render(label!("frame")).clear(output, clear);
        let finish = (view.as_ref().map(|view| &view.finish))
            .or(kept_view.as_ref().map(|kept| &kept.finish));
        if let Some(finish) = finish {
            frame_pass = finish.shows().fold(frame_pass, RenderPass::sample);
        }
        let frame_pass = frame_pass.add();
        self.window_passes.clear();
        let black = [0.0, 0.0, 0.0, 1.0];
        // After the output, the other windows that draw UI, in their order.
        for target in 1..=windows_drawn {
            let target = graph.target(target);
            let pass = graph.render(label!("window")).clear(target, black).add();
            self.window_passes.push(pass);
        }
        // Room for what the world can grow is found before anything is acquired. So a frame that
        // GPU memory has no room for is skipped whole, rather than failing midway.
        if let Err(error) = self.meshes.grow_scene() {
            let particles = renders_view.then_some(&mut self.particles);
            let (skips, most) = (&mut self.skips, self.most_skipped);
            return skipped(&mut self.frames, skips, most, particles, number, error);
        }
        let (meshes, lighting, particles) = (&self.meshes, &self.lighting, &self.particles);
        let shows_view = renders_view || shows_kept;
        let view_passes = view.as_ref();
        let bytes = arena_bytes(&data, view_passes, shows_view, meshes, lighting, particles);
        self.frames.reserve(bytes);
        let target = match &mut self.output {
            Output::Window(swapchain) => Target::Swapchain(swapchain),
            Output::Offscreen(image, ..) => Target::Image(image),
        };
        let others = (self.window_keys.iter().zip(&mut self.windows))
            .filter(|(key, _)| has_ui(key))
            .map(|(_, swapchain)| Target::Swapchain(swapchain));
        let history = antialiased.then(|| self.history.targets());
        let kept = effects
            .reflected
            .is_some()
            .then(|| self.reflected.targets());
        // The noise the occlusion uses, from the history. It's read before the frame takes the
        // history's images.
        let occlusion_noise = self.ao_history.noise(unjittered);
        let accumulated = effects
            .occluded
            .is_some()
            .then(|| self.ao_history.targets());
        let aired = (tables.is_some()).then(|| self.atmosphere_tables.targets());
        let lit = (plan.is_some()).then(|| self.sky_light.targets());
        let targets = iter::once(target)
            .chain(others)
            .chain(history.into_iter().flatten())
            .chain(kept.into_iter().flatten())
            .chain(accumulated.into_iter().flatten())
            .chain(aired.into_iter().flatten())
            .chain(lit.into_iter().flatten());
        let mut frame = {
            // Taken apart whole, so a frame that failed to begin borrows the frames no more.
            let begun = self.frames.begin(targets, &self.graph);
            let (begun, failed) =
                begun.map_or_else(|error| (None, Some(error)), |begun| (begun, None));
            if let Some(error) = failed {
                drop(begun);
                let particles = renders_view.then_some(&mut self.particles);
                let (skips, most) = (&mut self.skips, self.most_skipped);
                return skipped(&mut self.frames, skips, most, particles, number, error);
            }
            let Some(frame) = begun else {
                // The births the frame planned aren't written. One that shows a kept view planned
                // none, and the graph still holds the pool.
                if renders_view {
                    self.particles.forget();
                }
                return Ok(false);
            };
            frame
        };
        self.skips = 0;
        // The frame two before has finished, and what it read with it.
        self.picks.answer(frame.ids_read());
        let (finished, read) = frame.buffer_read(mesh::COUNTS);
        if let Some(&(_, counted, culled)) =
            (self.counted.iter()).find(|&&(number, ..)| number == finished && finished > 0)
        {
            self.drawn = counted;
            if culled && let Some(culled) = mesh::counts(read) {
                self.drawn += culled;
            }
        }
        // Reads what the meter found in that frame, for the view it metered: the game's or a
        // viewport's. Then finds what lit shading multiplies light by in this frame, as its view's
        // exposure adapts.
        for (adapting, name) in self.adapting.iter_mut().zip(exposure::METERED) {
            if let Some((metered, mean)) = exposure::metered(frame.buffer_read(name)) {
                adapting.meter(metered, mean);
            }
        }
        // Reports the image sky's sun that frame found. That sun lights from the next frame on.
        if let (Some(sun), Some((_, luminance))) = (self.sky_sun.read(&frame), sky) {
            sky::report(sun, luminance, data.lights);
        }
        let adapting = &mut self.adapting[usize::from(data.from_viewport)];
        let exposure = adapting.step(data.auto_exposure, data.exposure, number, data.time);
        self.exposed = exposure;
        debug_assert_eq!(number, frame.number(), "the frame begun is the one planned");
        self.meshes.upload(&mut frame, data.uploads)?;
        if let (Some(samples), Some(true), Some(trace)) =
            (modes.samples, modes.path_traced, &mut self.trace)
        {
            let seen = trace::Seen {
                number,
                size,
                clip_from_world: unjittered,
                lights: bytemuck::cast_slice(self.lighting.lights()),
                sky: sky.map(|(_, luminance)| luminance),
                prefiltered: plan.is_some(),
                exposure,
                uploaded: self.meshes.uploaded(),
                samples,
            };
            trace.prepare(&mut frame, &self.meshes, data.draws, &seen)?;
        }
        self.ui.write_textures(&mut frame)?;
        if let Some(smaa) = &mut self.smaa {
            smaa.write_textures(&mut frame)?;
        }
        let air = record_sky(&mut frame, &tables, &plan, &self.atmosphere, &self.sky)?;
        // Whether the frame keeps the view's colors for the next frame's reflections, and whether
        // it accumulates its ambient occlusion for the next frame. Both are noted once it's
        // submitted.
        let keeps = (view.as_ref()).is_some_and(|view| view.post.keep.is_some());
        let accumulates = (view.as_ref())
            .and_then(|view| view.drawn.early.as_ref())
            .is_some_and(|early| early.ao.is_some());
        let recorder = Recorder {
            meshes: &mut self.meshes,
            bloom: &self.bloom,
            tonemap: &self.tonemap,
            outline: &self.outline,
            fog: &self.fog,
            taa: &mut self.taa,
            smaa: &self.smaa,
            upscale: &self.upscale,
            view_mode: &self.view_mode,
            trace: &mut self.trace,
            sky: &self.sky,
            atmosphere: &self.atmosphere,
            view_read: &mut self.view_read,
            picks: &mut self.picks,
            lighting: &self.lighting,
            skinning: &self.skinning,
            particles: &mut self.particles,
            ao: &self.ao,
            reflections: &self.reflections,
            exposure: &self.exposure,
            depth_of_field: &self.depth_of_field,
            motion_blur: &mut self.motion_blur,
            lens: &self.lens,
            view_blur: &self.view_blur,
        };
        // What the view shows, the area it covers, what its unculled draws drew, and whether the
        // frame culled any.
        let (counts, view, culled) = match (view, kept_view, pixels_shown) {
            (Some(view), ..) => {
                let shown = view.finish.shown_as();
                let (counts, culled) = recorder.record_view(
                    &mut frame,
                    view,
                    &data,
                    &viewing,
                    exposure,
                    air,
                    occlusion_noise,
                )?;
                (counts, Some((shown, size)), culled)
            }
            (None, Some(kept), _) => {
                let shown = kept.finish.shown_as();
                let counts = recorder.record_kept(&mut frame, kept, &data, &viewing, exposure)?;
                (counts, Some((shown, size)), false)
            }
            (None, None, Some(shown @ Pixels { size, bytes, .. })) => {
                if data.read_picks {
                    self.picks.take(frame.number(), None);
                }
                let (texture, written) =
                    (self.pixels.as_mut()).expect("the pixels' texture was made");
                if let Some(bytes) = bytes {
                    frame.write_texture(texture, [0, 0], size, bytes)?;
                    *written = true;
                }
                (
                    DrawCounts::default(),
                    Some((
                        Shown::Texture(texture.index(), shown.placed()),
                        [width, height],
                    )),
                    false,
                )
            }
            (None, None, None) => {
                if data.read_picks {
                    self.picks.take(frame.number(), None);
                }
                (DrawCounts::default(), None, false)
            }
        };
        // The GPU's counts come back with the frame two later, which adds them.
        self.counted[(number % 2) as usize] = (number, counts, culled);
        self.traced = (modes.path_traced == Some(true))
            .then(|| self.trace.as_ref().map(TracePass::taken))
            .flatten();
        let presenter = Presenter {
            light,
            ui: &mut self.ui,
            view: &self.view,
            tonemap: &self.tonemap,
            window_keys: &self.window_keys,
            window_passes: &self.window_passes,
        };
        presenter.present(&mut frame, frame_pass, view, data.viewport, ui, windows)?;
        frame.submit()?;
        if renders_view {
            self.kept_view.drew();
        } else if shows_kept {
            self.kept_view.showed();
        }
        if let Some(tables) = &tables {
            self.atmosphere_tables.made(tables);
        }
        if let Some(plan) = &plan {
            self.sky_light.prefiltered(plan);
            self.sky_sun.prefiltered(plan, number);
        }
        if keeps {
            self.reflected
                .kept(drawing, rendered, unjittered, self.exposed);
        } else if data.view_mode.is_some() && effects.traced.is_some() {
            self.reflected.carry(drawing);
        }
        if accumulates {
            (self.ao_history).accumulated(drawing, rendered, view_projection, unjittered);
        }
        self.waited = self.frames.waited();
        Ok(true)
    }

    /// `data` relative to its origin, as the rest of the frame takes it: its draws, viewpoint and
    /// fog's height.
    ///
    /// It first moves what's kept from the frame before into this frame's origin, and forgets
    /// TAA's history at a cut. This runs before this frame's changes to the scene, and once,
    /// whether or not the frame renders.
    fn rebased<'a>(&mut self, data: RenderData<'a>) -> RenderData<'a> {
        let moved = (data.origin - self.origin).as_vec3();
        self.origin = data.origin;
        if moved != Vec3::ZERO {
            self.meshes.moved(moved);
            self.particles.moved(moved);
            self.taa.moved(moved);
            self.ao_history.moved(moved);
            self.reflected.moved(moved);
            self.motion_blur.moved(moved);
        }
        // TAA's history is of the view before the cut. It's forgotten even if this frame doesn't
        // render, so the next frame doesn't resolve against it either.
        if data.cut && !data.from_viewport {
            self.taa.forget();
        }
        RenderData {
            viewpoint: data.viewpoint.relative_to(data.origin),
            fog: (data.fog).map(|fog| Fog {
                height: (f64::from(fog.height) - data.origin.y) as f32,
                ..fog
            }),
            ..data
        }
    }

    /// The pixels the view shows in place of its draws, if it has an area (`has_view`), then those
    /// it shows of them.
    ///
    /// The pixels go into a texture of their size, remade as that size changes. Pixels to show
    /// again that no frame wrote at their size show nothing.
    fn pixels_of<'a>(
        &mut self,
        data: &RenderData<'a>,
        has_view: bool,
    ) -> Result<(Option<Pixels<'a>>, Option<Pixels<'a>>)> {
        let pixels = data.pixels.filter(|_| has_view);
        if let Some(Pixels {
            size,
            bytes: Some(_),
            ..
        }) = pixels
            && (self.pixels.as_ref()).is_none_or(|(texture, _)| texture.size() != size)
        {
            let [width, height] = size;
            let format = TextureFormat::Rgba8Srgb;
            let name = "view pixels";
            let texture = GpuTexture::new(&self.device, width, height, format, false, name)?;
            self.pixels = Some((texture, false));
        }
        let shown = pixels.filter(|Pixels { size, bytes, .. }| {
            (self.pixels.as_ref()).is_some_and(|(texture, written)| {
                texture.size() == *size && (bytes.is_some() || *written)
            })
        });
        Ok((pixels, shown))
    }

    /// What the view shows in place of its light, as `data` asks, making the passes that show it.
    ///
    /// Paths are traced on a device with ray queries. Otherwise the view shows black, warned of
    /// once while frames ask.
    fn modes<'a>(&mut self, data: &RenderData<'a>, renders_view: bool) -> Result<Modes<'a>> {
        let image_shown = match data.view_mode {
            Some(ViewMode::Image(name)) if renders_view => Some(name),
            _ => None,
        };
        if image_shown.is_some() && self.view_mode.is_none() {
            self.view_mode = Some(ViewModePass::new(&self.device)?);
        }
        if image_shown.is_none() {
            self.missing = None;
        }
        let samples = match data.view_mode {
            Some(ViewMode::PathTraced { samples }) if renders_view => Some(samples),
            _ => None,
        };
        let ray_query = self.device.ray_query();
        let path_traced = samples.map(|_| ray_query);
        if path_traced == Some(false) {
            if !self.no_ray_query {
                warn!(
                    code = codes::RENDERER_NO_RAY_QUERY.as_str(),
                    gpu = self.device.name(),
                    "the view shows paths traced, but the GPU has no ray queries: it shows black"
                );
                self.no_ray_query = true;
            }
            if self.view_mode.is_none() {
                self.view_mode = Some(ViewModePass::new(&self.device)?);
            }
        } else {
            self.no_ray_query = false;
        }
        if path_traced == Some(true) && self.trace.is_none() {
            self.trace = Some(TracePass::new(&self.device)?);
        }
        Ok(Modes {
            image_shown,
            samples,
            path_traced,
        })
    }

    /// The view's ambient occlusion and reflections, if it has a sky (`skied`), with the images
    /// they keep across frames made, or let go of by a frame rendering the view without them.
    fn effects(
        &mut self,
        data: &RenderData<'_>,
        renders_view: bool,
        skied: bool,
        rendered: [u32; 2],
        number: u64,
    ) -> Result<Effects> {
        // Ambient occlusion darkens only light from all around, and only a sky gives that light.
        // It needs a perspective, because it reads the perspective's depth.
        let perspective = matches!(data.viewpoint.projection, Projection::Perspective { .. });
        let occluded = (data.ambient_occlusion)
            .filter(|occlusion| occlusion.darkens() && skied && perspective);
        // The occlusion is averaged over frames in a history of the occlusion's size. A frame
        // rendering the view without occlusion lets the history go. The average is against what
        // the frame before accumulated, if it did at this size and the view isn't cut.
        let occlusion_size = ao::occlusion_size(rendered, self.half_size_occlusion);
        if occluded.is_some() {
            self.ao_history.prepare(&self.device, occlusion_size)?;
        } else if renders_view {
            self.ao_history.forget();
        }
        let occluded_against = (self.ao_history).against(number, rendered, data.cut);
        // Under a perspective, reflections trace through its depth against the colors the frame
        // before kept. Each reflecting frame keeps its colors for the next, in images of the view's
        // size. A frame rendering the view without reflections lets the images go.
        let reflected =
            (data.reflections).filter(|reflections| reflections.reflects() && skied && perspective);
        if reflected.is_some() {
            self.reflected.prepare(&self.device, rendered)?;
        } else if renders_view {
            self.reflected.forget();
        }
        // Reflections trace against the colors the frame before kept, if it kept them at this
        // size. They also take how that frame drew the colors.
        let traced = reflected.zip(self.reflected.traced_against(number, rendered));
        Ok(Effects {
            occluded,
            occlusion_size,
            occluded_against,
            reflected,
            traced,
        })
    }
}
