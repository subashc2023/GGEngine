//! A frame: which passes it runs, planned into its render graph, and their recording.

use std::time::{Duration, Instant};

use gg_core::math::{Mat4, Vec2, Vec3, Vec4, libm};
use gg_core::{Error, Result};
use gg_gpu::{
    ColorImage, Frame, Frames, ImageId, PassId, Target, Texture as GpuTexture, TextureFormat,
};
use tracing::{info, warn};

use crate::BounceLight;
use crate::atmosphere::AtmospherePass;
use crate::bounce_light::{self, BounceLightPass};
use crate::cluster::ClusterPlan;
use crate::color_grading::ColorGradingData;
use crate::display::OutputLight;
use crate::egui_frame::{EguiFrame, UiPass};
use crate::exposure::Adapting;
use crate::light::{EffectiveLights, LightSummary, effective_lights};
use crate::mesh::{CullPlan, LodView};
use crate::particles::ParticlePlan;
use crate::passes::Passes;
use crate::pick::Picks;
use crate::shadow::{CASCADES, Cascades, MAPS, Piece, Step, Tiles};
use crate::skin::SkinPlan;
use crate::sky::{SkyLit, SkyPass, Source};
use crate::tonemap::{self, Look};
use crate::trace::{self, TracePass};
use crate::traced::{TracedPlan, TracedScene};
use crate::upscale;
use crate::view::{OutlinePlan, View};
use crate::{
    AmbientOcclusion, Antialiasing, Channel, ColorGrading, DrawCounts, Fog, Hdr, ImagePlacement,
    OFFSCREEN, Output, Pixels, Projection, Reflections, RenderData, RenderLight, Renderer,
    ViewMode, Viewpoint, Viewport, ahead, ao, atmosphere, behind, bloom, codes, depth_of_field,
    exposure, fog, lamps, lens, mesh, motion_blur, near, reflections, sky, smaa, taa, view_blur,
    view_mode,
};

mod carried;
mod decide;
mod plan;
mod prepare;
mod record;

pub(crate) use carried::Carried;
use carried::{Bound, DeferredReleases, Planned, WorldDemand};
use decide::{Decided, Facts, Shows, decide};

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

/// Fixed headroom reserved in every frame's upload arena for small push/uniform uploads.
const ARENA_OVERHEAD: u64 = 1 << 20;

/// Running `(total_bytes, largest_upload)` accumulator for [`Frames::reserve_sized`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArenaTotals {
    total: u64,
    largest: u64,
}

impl ArenaTotals {
    fn new() -> Self {
        Self {
            total: ARENA_OVERHEAD,
            largest: 0,
        }
    }

    fn add_pair(&mut self, (total, largest): (u64, u64)) {
        self.total = self.total.saturating_add(total);
        self.largest = self.largest.max(largest);
    }

    fn add_one(&mut self, bytes: u64) {
        self.total = self.total.saturating_add(bytes);
        self.largest = self.largest.max(bytes);
    }

    fn finish(self) -> (u64, u64) {
        (self.total, self.largest)
    }
}

/// Arena bytes `(total, largest)` that UI textures and meshes upload for `ui` and drawn `windows`.
fn ui_upload_bytes(
    ui_pass: &UiPass,
    ui: Option<&EguiFrame<'_>>,
    window_keys: &[u64],
    windows: &[(u64, EguiFrame<'_>)],
) -> (u64, u64) {
    let mut totals = ArenaTotals {
        total: 0,
        largest: 0,
    };
    totals.add_pair(ui_pass.texture_upload_bytes());
    if let Some(ui) = ui {
        totals.add_pair(UiPass::frame_upload_bytes(ui));
    }
    for key in window_keys {
        if let Some((_, window)) = windows.iter().find(|(drawn, _)| drawn == key) {
            totals.add_pair(UiPass::frame_upload_bytes(window));
        }
    }
    totals.finish()
}

/// Arena bytes `(total, largest)` that SMAA uploads on the first frame its lookup textures write.
fn smaa_upload_bytes(smaa: Option<&smaa::SmaaPass>) -> (u64, u64) {
    smaa.map_or((0, 0), smaa::SmaaPass::upload_bytes)
}

/// Arena bytes `(total, largest)` that `pixels` uploads when new pixel bytes accompany the frame.
fn pixels_upload_bytes(pixels: Option<Pixels<'_>>) -> (u64, u64) {
    let bytes = pixels
        .and_then(|p| p.bytes)
        .map_or(0, |b| (b.len() as u64).next_multiple_of(16));
    (bytes, bytes)
}

/// Returns whether `error` is a pre-acquire GPU OOM that can skip or fall back cleanly.
fn is_skippable_oom(frames: &Frames, error: &Error) -> bool {
    error.code() == gg_gpu::codes::GPU_OUT_OF_MEMORY && !frames.failed()
}

/// The most bytes `(total, largest)` a frame takes of its upload arena, plus [`ARENA_OVERHEAD`].
///
/// Accounts for every table rewrite/dirty write, written textures, draw and canvas arrays
/// (including kept-sprite `slots`), UI textures and meshes, SMAA lookup textures, `RenderData::pixels`,
/// lighting, particles, skinning, color grading, atmosphere, and traced tables. When `canvas_only`
/// is true, excludes world-only tables, draws, lights, particles, SMAA, and traced uploads.
fn arena_bytes(
    data: &RenderData<'_>,
    view: &ViewPlan<'_>,
    passes: &Passes,
    ui: Option<&EguiFrame<'_>>,
    window_keys: &[u64],
    windows: &[(u64, EguiFrame<'_>)],
    canvas_only: bool,
) -> (u64, u64) {
    let aligned = |bytes: usize| (bytes as u64).next_multiple_of(16);
    let mut totals = ArenaTotals::new();
    totals.add_pair(passes.meshes.pending_upload_bytes(
        data.uploads,
        data.draws,
        data.canvas,
        canvas_only,
    ));
    totals.add_pair(ui_upload_bytes(&passes.ui, ui, window_keys, windows));
    match view {
        ViewPlan::CanvasOnly(_) => {
            totals.add_pair(mesh::draws_bytes(data.canvas));
        }
        ViewPlan::Pixels(pixels) => {
            totals.add_pair(pixels_upload_bytes(Some(*pixels)));
        }
        ViewPlan::Nothing => {}
        ViewPlan::Kept(kept) => {
            totals.add_pair(mesh::draws_bytes(data.draws));
            totals.add_pair(mesh::draws_bytes(data.canvas));
            totals.add_one(aligned(size_of_val(data.draws.joints.as_slice())));
            totals.add_one(aligned(size_of_val(passes.lighting.lights())));
            totals.add_one(passes.particles.upload_bytes());
            if kept.finish.grades {
                totals.add_one(aligned(size_of::<ColorGradingData>()));
            }
        }
        ViewPlan::View(view) => {
            totals.add_one(aligned(size_of_val(passes.lighting.lights())));
            if data.atmosphere.is_some() {
                totals.add_one(aligned(size_of::<atmosphere::AtmosphereData>()));
            }
            if view.finish.grades {
                totals.add_one(aligned(size_of::<ColorGradingData>()));
            }
            if view.skin.is_some() {
                totals.add_one(aligned(size_of_val(data.draws.joints.as_slice())));
                totals.add_one(aligned(passes.skinning.prev_joints_bytes()));
            }
            let mut has_traced = false;
            if view.finish.outline.is_some() {
                totals.add_pair(mesh::draws_bytes(&passes.outlined.solid));
                totals.add_pair(mesh::draws_bytes(&passes.outlined.shaded));
            }
            match &view.raster {
                ViewRaster::None => {}
                ViewRaster::IdsOnly(ids) => {
                    totals.add_pair(mesh::draws_bytes(data.draws));
                    totals.add_pair(mesh::draws_bytes(data.canvas));
                    if let Some(cull) = &ids.cull {
                        totals.add_one(cull.upload_bytes());
                    }
                }
                ViewRaster::Full(full) => {
                    totals.add_pair(mesh::draws_bytes(data.draws));
                    totals.add_pair(mesh::draws_bytes(data.canvas));
                    totals.add_one(passes.particles.upload_bytes());
                    if let Some(lamps) = &full.before.lamps {
                        totals.add_pair(passes.meshes.lamp_casters.bytes());
                        totals.add_one(aligned(lamps.faces * size_of::<lamps::GpuFace>()));
                    }
                    if let Some(cull) = &full.before.cull {
                        totals.add_one(cull.upload_bytes());
                    }
                    has_traced = full.before.traced.is_some();
                    if full.before.bounce.is_some() {
                        let lights = passes.lighting.lights();
                        totals.add_one(BounceLightPass::upload_bytes(lights));
                    }
                    if full
                        .drawn
                        .opaque
                        .early()
                        .and_then(|early| early.reflections.as_ref())
                        .is_some_and(reflections::Plan::has_rt)
                    {
                        totals.add_one(reflections::ReflectionPass::rt_upload_bytes());
                    }
                    if (full.drawn.glass.as_ref()).is_some_and(|glass| glass.rays.is_some()) {
                        totals.add_one(reflections::GlassRays::upload_bytes());
                    }
                    totals.add_one(reflections::ReflectionPass::resolve_upload_bytes());
                    if full
                        .drawn
                        .opaque
                        .early()
                        .is_some_and(|early| early.near.is_some())
                    {
                        totals.add_one(near::NearPass::upload_bytes());
                    }
                    if full.post.coc.is_some() {
                        totals
                            .add_one(aligned(depth_of_field::DepthOfFieldPass::coc_upload_bytes()));
                    }
                }
            }
            if (view.finish.trace.is_some() || has_traced)
                && let Some(traced) = passes.traced.as_ref()
            {
                totals.add_pair(traced.upload_bytes(&passes.meshes, data.draws));
            }
        }
    }
    if !canvas_only {
        totals.add_pair(smaa_upload_bytes(passes.smaa.as_ref()));
    }
    totals.finish()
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
/// staged history at a resize, is freed before the next frame tries again.
fn skipped(
    frames: &mut Frames,
    skips: &mut u32,
    most: Option<u32>,
    number: u64,
    error: Error,
) -> Result<bool> {
    if !is_skippable_oom(frames, &error) {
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
    let _zone = gg_core::zone!("skipped frame's pause");
    std::thread::sleep(SKIPPED_PAUSE);
    Ok(false)
}

/// Whether a frame of `data` draws the view smaller to keep to its time
/// ([`RenderData::frame_time`]): where temporal antialiasing resolves the view's light, which hides a
/// change of scale.
fn keeps_to_time(data: &RenderData<'_>) -> bool {
    data.antialiasing == Antialiasing::Taa && data.view_mode.is_none() && data.pixels.is_none()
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
    skin: Option<SkinPlan>,
    raster: ViewRaster,
    finish: Finish,
}

/// The raster passes of a frame rendering the game's view.
#[expect(
    clippy::large_enum_variant,
    reason = "made on the stack each frame: boxing the view's raster passes would allocate"
)]
enum ViewRaster {
    /// Skipped: paths traced show in the view's place and nothing reads IDs.
    None,
    /// Minimal passes at the view's own size to populate IDs for picks while paths
    /// traced show in its place.
    IdsOnly(IdsRaster),
    /// The full raster pipeline.
    Full(FullRaster),
}

/// Minimal raster passes that populate the view's IDs at its own size while paths traced show in
/// its place.
struct IdsRaster {
    cull: Option<CullPlan>,
    first: PassId,
    second: Option<PassId>,
    canvas: Option<Canvas>,
}

/// The full raster passes of a view.
struct FullRaster {
    before: Before,
    drawn: Drawn,
    post: Post,
}

/// The passes of a view that shows the blurred colors an earlier frame left
/// ([`kept_view`](crate::kept_view)).
struct KeptPasses {
    canvas: Option<Canvas>,
    finish: Finish,
}

/// The passes of a view that shows only its canvas over black when the world didn't fit in GPU
/// memory.
struct CanvasOnlyPasses {
    canvas: Canvas,
    look: Look,
    sdr: Option<(ImageId, PassId)>,
    hdr: Option<(ImageId, PassId)>,
    kept: Option<ImageId>,
    read_view: Option<PassId>,
}

impl CanvasOnlyPasses {
    /// What tonemapping reads: no world image (`None`) and the canvas overlay.
    fn sources(&self) -> tonemap::Sources {
        tonemap::Sources {
            colors: None,
            canvas: Some(self.canvas.colors),
            bloom: None,
        }
    }

    /// The images the frame's pass samples to show the canvas fallback.
    fn shows(&self) -> impl Iterator<Item = ImageId> + use<> {
        let tonemapped = self.kept.is_none().then(|| self.sources().images());
        self.kept
            .into_iter()
            .chain(tonemapped.into_iter().flatten())
    }

    /// How the frame's pass shows the canvas fallback.
    fn shown(&self) -> Shown {
        match self.kept {
            Some(image) => Shown::Image(image),
            None => Shown::Tonemapped(Tonemapped {
                sources: self.sources(),
                look: self.look,
            }),
        }
    }
}

/// What a frame planned for the game's view, as [`Decided::shows`] says.
#[expect(
    clippy::large_enum_variant,
    reason = "made on the stack each frame: boxing the view's passes would allocate"
)]
enum ViewPlan<'a> {
    Nothing,
    Pixels(Pixels<'a>),
    CanvasOnly(CanvasOnlyPasses),
    Kept(KeptPasses),
    View(ViewPasses),
}

/// What comes before the view's first pass, besides skinning.
struct Before {
    particles: Option<ParticlePlan>,
    /// Culls the view's batched runs, the shadows' casters and what covers the fog.
    cull: Option<CullPlan>,
    /// Builds or refits the traced scene's acceleration structures and emitter tree before
    /// before-view ray-tracing passes run.
    traced: Option<TracedPlan>,
    /// Updates bounce light's probes, if the frame takes bounce light.
    bounce: Option<bounce_light::Plan>,
    clusters: Option<ClusterPlan>,
    shadows: Option<ShadowPasses>,
    lamps: Option<LampPasses>,
    /// Draws what covers the fog from above, and its depth, if the frame fits a cover
    /// ([`fog::Volumed::cover`]).
    cover: Option<(PassId, ImageId)>,
}

/// The view's draws and the images they draw into, at the size it renders at.
struct Drawn {
    /// What the view draws into, in HDR.
    hdr: ImageId,
    ids: ImageId,
    /// How far what's opaque in the view moved in the world since the frame before.
    motion: ImageId,
    /// Which pixels carry lit shading, for auto-exposure metering.
    lit: ImageId,
    depth: ImageId,
    opaque: Opaque,
    /// Keeps the light that what's opaque shows, for the next frame's occlusion under bounce light.
    light: Option<ao::LightPlan>,
    /// Finds what the view shows nearest from opaque depth, for bounce light's cascades.
    focus: Option<bounce_light::FocusPlan>,
    /// Fogs what's opaque, the sky or clear color included, from the view's depth.
    fog: Option<fog::Plan>,
    blended: Option<Blended>,
    /// Glass, if the view draws any, in a pass of its own.
    glass: Option<Glass>,
}

/// The pass of glass, after the pass that draws glass splits there, and what's behind the glass.
///
/// The pass draws all glass, then what blends after the scene's place
/// ([`Part::FromGlass`](crate::mesh::Part::FromGlass)): where what blends splits at glass, only
/// what isn't behind the nearest glass of what splits.
struct Glass {
    behind: behind::Plan,
    /// The rays of what the nearest glass reflects off the view, where the frame traces
    /// reflections.
    rays: Option<reflections::GlassRays>,
    pass: PassId,
}

/// How the game's view draws what's opaque, in a frame's graph.
///
/// Each way's first pass draws what the culling's first pass keeps, or everything if nothing is
/// culled. Its second, where the view culls, draws what the culling's second pass keeps.
enum Opaque {
    /// The culled runs of the opaque and masked model shaders draw into a visibility buffer by their
    /// meshlets, in the two passes. A compute pass then shades the view from it, and `rest` draws
    /// everything else: the sky, culled runs drawn otherwise and what blends, unless what blends
    /// draws apart ([`Blended`]). Only a view that culls by meshlets has one.
    Visibility {
        visibility: ImageId,
        first: PassId,
        second: PassId,
        /// Ambient occlusion and reflections, if the view has either.
        early: Option<EarlyPasses>,
        shade: PassId,
        /// Shades what has layers over its material, if the plan has any ([`CullPlan::layered`]).
        layers: Option<PassId>,
        rest: PassId,
    },
    /// The two passes draw only every culled run's depth, for the ambient occlusion and
    /// reflections. Then `view` draws the view shaded. Only a view that culls and has either
    /// draws so without a visibility buffer.
    DepthFirst {
        first: PassId,
        second: PassId,
        early: EarlyPasses,
        view: PassId,
    },
    /// Shaded as drawn: one pass, or two where the view culls. Never with ambient occlusion or
    /// reflections.
    Forward {
        first: PassId,
        second: Option<PassId>,
    },
}

impl Opaque {
    /// The ambient occlusion and reflections, if the view has either.
    fn early(&self) -> Option<&EarlyPasses> {
        match self {
            Self::Visibility { early, .. } => early.as_ref(),
            Self::DepthFirst { early, .. } => Some(early),
            Self::Forward { .. } => None,
        }
    }
}

/// The passes after the view's draws, in [`RenderData`]'s order, and the canvas.
struct Post {
    taa: Option<taa::Plan>,
    /// Temporally resolves thin-lens circles of confusion at the view's size under TAA.
    coc: Option<depth_of_field::CocPlan>,
    /// Copies this frame's drawn depth into TAA's previous-depth target after `taa` and `coc`.
    taa_keep_depth: Option<PassId>,
    smaa: Option<smaa::Plan>,
    /// Keeps the view's colors, drawn and antialiased, for the next frame's reflections.
    keep: Option<reflections::Keep>,
    /// Meters the view, if its exposure adapts.
    exposure: Option<exposure::Plan>,
    focus: Option<depth_of_field::Plan>,
    blur: Option<motion_blur::Plan>,
    /// Blooms the view, if it blooms.
    bloom: Option<bloom::Plan>,
    lens: Option<lens::Plan>,
    /// Blurs the view under its canvas, if it's blurred.
    defocus: Option<view_blur::Plan>,
    /// Upscales the view to its own size, if it renders below that size: its colors, unless TAA
    /// resolved them at that size, and its IDs where they're read.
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
    /// Shows an image the frame makes in the view's place, or black for paths traced by a renderer
    /// that traces nothing.
    view_mode: Option<view_mode::Plan>,
    /// Traces paths in the view's place.
    trace: Option<trace::Plan>,
    /// What the tonemapping samples: the view after all its passes, or an image shown in its
    /// place.
    shown: ImageId,
    /// The canvas's colors, laid over `shown` as it's tonemapped, unless an image or paths traced
    /// show in the view's place.
    canvas: Option<ImageId>,
    /// The bloom the tonemapping blends into `shown`, where bloom's last pass doesn't run and the
    /// view shows its own colors.
    bloom: Option<bloom::Late>,
    /// Whether the tonemapping applies the frame's color grading.
    grades: bool,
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
    /// The read of the view's light, `shown`, where it isn't traced ([`Viewing::read_light`]).
    read_light: Option<PassId>,
}

impl Finish {
    /// What a pass that tonemaps the view reads.
    fn sources(&self) -> tonemap::Sources {
        tonemap::Sources {
            colors: Some(self.shown),
            canvas: self.canvas,
            bloom: self.bloom,
        }
    }

    /// The images the frame's pass samples to show the view.
    fn shows(&self) -> impl Iterator<Item = ImageId> + use<> {
        let tonemapped = self.kept.is_none().then(|| self.sources().images());
        self.kept
            .into_iter()
            .chain(tonemapped.into_iter().flatten())
    }

    /// How the frame's pass shows the view, with `grading` stamped into its [`Look`].
    fn shown_as(&self, grading: u64) -> Shown {
        match self.kept {
            Some(image) => Shown::Image(image),
            None => Shown::Tonemapped(Tonemapped {
                sources: self.sources(),
                look: Look {
                    grading,
                    ..self.look
                },
            }),
        }
    }
}

/// The game's view's upscaling to its own size, in a frame's graph: the pass, and what it
/// samples. That is the colors, unless TAA resolved them at the view's size, and the IDs if
/// something reads them.
struct Upscale {
    pass: PassId,
    sampled: (Option<ImageId>, Option<ImageId>),
}

/// The game's view's ambient occlusion and reflections, in a frame's graph. They need the depth and
/// world motion of what's opaque before any of it shades.
///
/// - With a visibility buffer, which has its draws' depth, the culled runs drawn otherwise draw
///   only their depth into an image of their own, if any such runs may be drawn.
/// - When reflecting, a compute pass finds the visibility buffer's normals and world motion, and
///   depth-only runs draw normals and motion where they're nearest. The rays are traced about
///   these normals.
/// - When occluding without reflections, `motion` and `drawn_motion` write world motion alone for
///   ambient occlusion's temporal reprojection.
/// - When reflecting, the culled runs draw the depth of their far sides
///   ([`Way::BackFaces`](crate::mesh::Way::BackFaces)).
/// - Without a visibility buffer, the view draws depth first ([`Opaque::DepthFirst`]).
struct EarlyPasses {
    depth: Option<PassId>,
    normals: Option<(PassId, ImageId)>,
    motion: Option<PassId>,
    drawn_normals: Option<(PassId, ImageId)>,
    drawn_motion: Option<PassId>,
    /// Whether `Drawn::motion` was already written before `view shading` on the visibility path.
    early_motion: bool,
    /// Whether forward opaque draws share the prepassed `"view depth"` and draw with `EQUAL`
    /// depth compare (no depth clear or depth write).
    depth_shared: bool,
    back: Option<(PassId, ImageId)>,
    ao: Option<ao::Plan>,
    near: Option<near::Plan>,
    reflections: Option<reflections::Plan>,
    /// What rays read of the scene, where near light or reflections trace any.
    rays: Option<reflections::RtPlanInputs>,
}

impl EarlyPasses {
    /// What the view's shading passes sample: the ambient occlusion and reflections the view has.
    fn sampled(&self) -> [Option<ImageId>; 4] {
        let [colors, surfaces, planes] =
            (self.reflections.as_ref()).map_or([None; 3], reflections::Plan::sampled);
        [
            (self.near.as_ref().map(near::Plan::image)).or(self.ao.as_ref().map(ao::Plan::image)),
            colors,
            surfaces,
            planes,
        ]
    }
}

/// The pass that draws what blends apart from what's opaque: after the fog's pass, after the
/// distances' pass that soft particles read, or after the depth of the nearest glass, where what
/// blends splits at glass.
///
/// What blends fogs itself, because a pass over the colors would fog it as though it were as far as
/// what's behind it. Soft particles read the view's depth, which no pass samples while it tests it.
/// What blends behind glass draws before the copy of what's behind glass
/// ([`Part::BehindGlass`](crate::mesh::Part::BehindGlass)), so glass shows it. The pass samples all
/// that shading samples, because lit blended draws read the same frame data.
struct Blended {
    /// The distances' pass and the distances, where soft particles draw and something is opaque.
    distances: Option<(PassId, ImageId)>,
    /// The pass of the nearest glass's depth and the depth
    /// ([`Way::GlassDepth`](crate::mesh::Way::GlassDepth)), where what blends splits at glass.
    glass_depth: Option<(PassId, ImageId)>,
    pass: PassId,
}

/// The shadows' cascades, fitted to the view and placed in their maps, and what the frame draws of
/// each cascade's maps, before the view's pass samples them.
struct ShadowPasses {
    cascades: Cascades,
    /// The map of each cascade that the view reads, its still map, or its moving map where
    /// something moves over it, then the map past them. They're the frame's targets.
    /// `None` for that one where the view ends within their reach.
    maps: [Option<ImageId>; MAPS],
    draws: [ShadowDraw; MAPS],
    moving: [Option<MovingDraw>; CASCADES],
    /// Each cascade's pass drawing what glass lets through, after its shadow map, and the map it
    /// draws, where glass casts ([`crate::shadow`]).
    passing: Option<[(PassId, ImageId); CASCADES]>,
}

impl ShadowPasses {
    /// The maps as a pass that samples them takes them, by `sampled`'s indices. 0 for one the view
    /// never reads.
    fn sampled(&self, sampled: &dyn Fn(ImageId) -> u32) -> [u32; MAPS] {
        self.maps.map(|map| map.map_or(0, sampled))
    }
}

/// What a frame draws of its lamps' shadows ([`crate::lamps`]), before the view's passes sample
/// them.
#[derive(Clone, Copy)]
struct LampPasses {
    /// The tiles of what holds still, into a scratch map, then their copy into the atlas.
    still: Option<(PassId, PassId)>,
    /// The copy of the atlas's tiles into the moving atlas, then what moves over them.
    moving: Option<(PassId, PassId)>,
    /// The atlas, and the moving atlas if the view reads it.
    atlases: [Option<ImageId>; 2],
    /// How many tiles its shaders read.
    faces: usize,
    size: [u32; 2],
    /// `lamp_pixel` of [`FrameData`](mesh::FrameData).
    pixel: f32,
}

impl LampPasses {
    /// The atlases as a pass that samples them takes them, by `sampled`'s indices: the still one
    /// in the moving one's place where the view reads none.
    fn sampled(self, sampled: &dyn Fn(ImageId) -> u32) -> [u32; 2] {
        let [still, moving] = self.atlases.map(|atlas| atlas.map(sampled));
        let still = still.unwrap_or(0);
        [still, moving.unwrap_or(still)]
    }
}

/// The first texel of the tiles a pass draws, and how many across and down they span.
type Extent = ([u32; 2], [u32; 2]);

/// A frame's lamps' shadows before its passes are planned.
#[derive(Clone, Copy)]
struct Lamped {
    /// The atlas's target. The moving atlas follows, if `moving`.
    first: usize,
    moving: bool,
    still: Option<Extent>,
    movers: Option<Extent>,
    faces: usize,
    size: [u32; 2],
    scratch: [u32; 2],
}

/// What a frame draws of a cascade's still map, as its [`Redraw`](crate::shadow::Redraw) says.
#[derive(Clone, Copy)]
enum ShadowDraw {
    /// Nothing: the map holds all the view needs.
    Held,
    /// The map, cleared first: what holds still over `tiles`, or all that casts inside the view's
    /// outline for `None`.
    Map { pass: PassId, tiles: Option<Tiles> },
    /// What holds still over `tiles`, into the frame's scratch map, then the copy of those tiles
    /// from it into the map.
    Part {
        pass: PassId,
        copy: PassId,
        tiles: Tiles,
    },
}

/// What a frame does with a cascade's moving map, as its [`Moving`](crate::shadow::Moving) says.
#[derive(Clone, Copy)]
struct MovingDraw {
    /// The copy of `copied` from the still map, if any.
    copy: Option<PassId>,
    copied: Tiles,
    /// The tiles what moves is drawn over, and the pass of each stretch of the map they're in.
    drawn: Tiles,
    passes: [Option<(PassId, Piece)>; 4],
}

/// A frame's shadows before its passes are planned: the cascades, what the frame does with each
/// one's maps, and the first targets of the still maps and of the moving maps.
#[derive(Clone, Copy)]
struct Shadowed {
    cascades: Cascades,
    steps: [Step; MAPS],
    first: usize,
    moving_first: usize,
    /// Whether glass casts what it lets through.
    passing: bool,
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
    sources: tonemap::Sources,
    look: Look,
}

/// What a frame decided about the game's view before planning its passes. A field without a doc
/// is [`Renderer::render_frame`]'s local of its name, or the field of its name in [`Decided`],
/// [`Effects`] or the renderer.
#[derive(Clone, Copy)]
struct Viewing<'a> {
    /// What the view's draws render at: `view_size` by the render scale, or less to keep to the
    /// frame's time.
    size: [u32; 2],
    /// The most `size` may be, as big as what's kept of it over frames.
    most: [u32; 2],
    /// The view's own size, which the canvas, outline and picks take.
    view_size: [u32; 2],
    /// What the passes after antialiasing run at: `view_size` where TAA resolves, which upscales,
    /// else `size`. Depth, motion and IDs stay at `size`.
    post_size: [u32; 2],
    /// Whether the colors are upscaled from `post_size` before the canvas: `size` is below
    /// `view_size` and TAA doesn't resolve.
    upscaled: bool,
    /// Whether a pass after the canvas reads the view's IDs: the picks' or a view mode's.
    ids_read: bool,
    /// Whether the frame reads picks, because some wait.
    picks_read: bool,
    /// What of what the frame outlines draws, if anything does: whether any draws shaded
    /// ([`Outlined`](crate::mesh::Outlined)).
    outlines: Option<bool>,
    /// The frame's number less the frames that showed a kept view. What accumulates over frames
    /// goes by it, as if those frames weren't between.
    number: u64,
    unjittered: Mat4,
    /// Unjittered main-view LOD basis at `size`, used for shadow LOD flooring and large-triangle
    /// forward routing.
    lod: LodView,
    view_projection: Mat4,
    jitter: Vec2,
    antialiased: bool,
    /// Whether the view's antialiasing is SMAA.
    smaa: bool,
    image_shown: Option<&'a str>,
    /// Whether the view shows paths traced: `Some(true)` if the renderer traces.
    path_traced: Option<bool>,
    /// Whether the traced scene uses hardware ray queries ([`TracedScene::uses_queries`]).
    uses_queries: bool,
    raster_skipped: bool,
    ids_only: bool,
    /// The emitters the traced scene plans its tree's room for ([`TracedScene::emitter_room`]).
    emitter_room: u32,
    /// The bytes of micromaps the traced scene bakes ([`TracedScene::baking`]).
    baking: u64,
    /// Whether the view's light is read back ([`Renderer::read_light`]). A frame reads one image
    /// back, so never in a frame reading its view back.
    read_light: bool,
    atmosphere: Option<atmosphere::Seen>,
    /// Brightest directional light lighting the fog, after atmosphere dimming or image-sky sun
    /// replacement.
    fog_sun: Option<RenderLight>,
    /// Whether the first of the lights shining is an image sky's sun, which paths traced take
    /// from the sky's image instead.
    image_sun: bool,
    sky: Option<(Source, f32)>,
    tables: &'a Option<atmosphere::Plan>,
    plan: &'a Option<sky::Plan>,
    held: Option<SkyLit>,
    /// Whether the frame's fog shows.
    fogged: bool,
    /// What the frame takes of the fog's volume, if it fogs through one.
    fog_volume: Option<fog::Volumed>,
    /// [`carried::Firsts::fog`].
    fog_first: usize,
    /// Prepared bounce light state for this frame, if active.
    bounce: Option<bounce_light::FrameState>,
    /// How the frame before found its occlusion.
    occlusion_found: ao::Found,
    visibility_buffer: bool,
    /// Whether the view draws glass, before which its pass splits to copy what's behind it
    /// ([`crate::behind`]): what glass reflects, and what glass that bends light lets through.
    /// Only where it shows its light.
    glassy: bool,
    /// Whether the view draws glass that bends light, whose solids' back faces draw before it.
    bends: bool,
    /// Whether any glass draw this frame has non-zero roughness and needs the `"behind glass"` mip
    /// pyramid.
    rough_glass: bool,
    /// Whether what blends splits at the view's glass: where it draws glass, and blends after the
    /// scene's place by shaders that split ([`Part::BehindGlass`](crate::mesh::Part::BehindGlass)).
    /// What blends then draws apart from what's opaque, after the depth of the nearest glass.
    splits: bool,
    occluded: Option<AmbientOcclusion>,
    occluded_against: Option<Mat4>,
    occlusion_size: [u32; 2],
    reflected: Option<Reflections>,
    /// The reflections the frame traces, and the colors the frame before kept for them, if it did.
    traced: Option<(Reflections, Option<reflections::Kept>)>,
    /// How reflections' rays spread over their lobes, under antialiasing over frames.
    lobes: Option<reflections::Lobes>,
    /// Whether SSR misses fall back to ray-traced reflections through `Before::traced`.
    rt_reflections: bool,
    /// TAA's first target ([`carried::Firsts::taa`]).
    resolved: usize,
    /// Whether TAA's history was staged afresh this frame (suppresses history read without
    /// mutating `TaaPass::last` before `Frames::begin`).
    taa_fresh: bool,
    /// Whether thin-lens depth of field temporally resolves circles of confusion this frame.
    dof_coc: bool,
    /// Whether depth of field's CoC history was staged afresh this frame.
    dof_coc_fresh: bool,
    /// [`carried::Firsts::dof_coc`].
    dof_coc_first: usize,
    /// [`carried::Firsts::reflections`].
    reflections_first: usize,
    /// [`carried::Firsts::ao`].
    occlusion_first: usize,
    /// How the view gathers its light in place of the occlusion, and [`carried::Firsts::near`].
    near: Option<near::Gathers>,
    near_first: usize,
    /// What the frame's output shows.
    light: OutputLight,
    /// Whether the frame keeps the view tonemapped in 8-bit sRGB: for a read back, and for an SDR
    /// output's outline, or UI that paints the view among its shapes.
    sdr_kept: bool,
    /// Whether the frame keeps the view tonemapped in floats: for an HDR output's outline, or UI
    /// that paints the view.
    hdr_kept: bool,
}

/// Only the frame that recorded a read can supply its pixels.
#[derive(Default)]
pub(super) struct ViewRead {
    pub(super) pixel: Option<[u32; 2]>,
    pub(super) frame: u64,
}

impl ViewRead {
    fn record(&mut self, frame: &mut Frame<'_>, pass: PassId) -> Result<()> {
        match self.pixel {
            Some(at) => frame.read_pixel(pass, at)?,
            None => frame.read_image(pass)?,
        }
        self.frame = frame.number();
        Ok(())
    }
}

/// What recording the game's view writes besides the frame: the passes, the picks, and the number
/// of the last frame that read the view back.
///
/// They're borrowed apart from the renderer's frames, graph and targets, because the frame being
/// recorded holds those.
struct Recorder<'a> {
    passes: &'a mut Passes,
    view_read: &'a mut ViewRead,
    /// The number of the last frame that read the view's light back.
    light_read: &'a mut u64,
    picks: &'a mut Picks,
}

/// Ambient occlusion and reflections, as a frame takes them: see [`Viewing`]'s fields of the same
/// names.
struct Effects {
    occluded: Option<AmbientOcclusion>,
    near: Option<near::Gathers>,
    occlusion_size: [u32; 2],
    occluded_against: Option<Mat4>,
    reflected: Option<Reflections>,
    traced: Option<(Reflections, Option<reflections::Kept>)>,
    /// Whether SSR misses fall back to ray-traced reflections this frame.
    rt_reflections: bool,
    /// Whether the view fogs through a volume ([`fog::volumed`]).
    volumed: bool,
    /// Whether the view retains bounce light probe atlases (including on non-bounce shading channels).
    bounce_retained: bool,
    /// The bounce light the view dispatches this frame, if any.
    bounced: Option<BounceLight>,
}

/// Reads what the frame two before `frame` found, which has finished: the IDs its `picks` asked
/// for, what it drew of the draws it didn't cull and of those it culled, as `counted` noted, and
/// what the meter found for the view it metered.
fn read_back(
    frame: &Frame<'_>,
    picks: &mut Picks,
    counted: &[(u64, DrawCounts, bool); 2],
    drawn: &mut DrawCounts,
    adapting: &mut [Adapting; 2],
) {
    picks.answer(frame.ids_read());
    let (finished, read) = frame.buffer_read(mesh::COUNTS);
    if let Some(&(_, counted, culled)) =
        (counted.iter()).find(|&&(number, ..)| number == finished && finished > 0)
    {
        *drawn = counted;
        if culled && let Some(culled) = mesh::counts(read) {
            *drawn += culled;
        }
    }
    // The game's view's or a viewport's.
    for (adapting, name) in adapting.iter_mut().zip(exposure::METERED) {
        if let Some((metered, mean)) = exposure::metered(frame.buffer_read(name)) {
            adapting.meter(metered, mean);
        }
    }
}

/// Writes the `pixels` that come with the frame into their texture, which `texture` holds with
/// whether a frame has written it. Returns how the frame shows them.
fn show_pixels(
    frame: &mut Frame<'_>,
    texture: &mut Option<(GpuTexture, bool)>,
    pixels: Pixels<'_>,
) -> Result<Shown> {
    let (texture, written) = texture.as_mut().expect("the pixels' texture was made");
    if let Some(bytes) = pixels.bytes {
        frame.write_texture(texture, [0, 0], pixels.size, bytes)?;
        *written = true;
    }
    Ok(Shown::Texture(texture.index(), pixels.placed()))
}

/// Uploads `color_grading` into `frame`'s arena when `grades`, returning its 16-byte-aligned
/// device address, or 0 otherwise.
fn upload_grading(
    frame: &mut Frame<'_>,
    grades: bool,
    color_grading: &ColorGrading,
) -> Result<u64> {
    if !grades {
        return Ok(0);
    }
    Ok(frame
        .upload(bytemuck::bytes_of(&color_grading.data()))?
        .address())
}

/// What a frame made ready before it plans its passes ([`Renderer::ready`]).
struct Ready {
    /// The frame's offset for TAA, and its world-to-clip matrix off by it.
    jitter: Vec2,
    view_projection: Mat4,
    /// Whether TAA's history images were staged afresh this frame.
    taa_fresh: bool,
    /// Whether thin-lens depth of field temporally resolves circles of confusion this frame.
    dof_coc: bool,
    /// Whether depth of field's CoC history images were staged afresh this frame.
    dof_coc_fresh: bool,
    /// The atmosphere shown in place of an image sky, if any.
    atmosphere: Option<atmosphere::Seen>,
    /// What the sky's light is prefiltered from, and what a texel of 1 stands for.
    sky: Option<(Source, f32)>,
    effects: Effects,
}

/// Records the atmosphere's tables, if the frame shows an atmosphere, and the sky's prefiltering,
/// if the frame `plan`s it. Returns where the atmosphere's data is: the sky's draw and cube read
/// that data too.
fn record_sky(
    frame: &mut Frame<'_>,
    tables: &Option<atmosphere::Plan>,
    plan: &Option<sky::Plan>,
    atmosphere: Option<&AtmospherePass>,
    sky: Option<&SkyPass>,
) -> Result<Option<u64>> {
    let air = match tables {
        Some(tables) => {
            let atmosphere = atmosphere.expect("atmosphere pass prepared before frame");
            Some(atmosphere.record(frame, tables)?)
        }
        None => None,
    };
    if let Some(plan) = plan {
        let sky = sky.expect("sky pass prepared before frame");
        match (tables, air) {
            (Some(tables), Some(air)) => {
                let atmosphere = atmosphere.expect("atmosphere pass prepared before frame");
                atmosphere.cube(frame, plan, tables, air);
            }
            _ => sky.image_to_cube(frame, plan),
        }
        sky.prefilter(frame, plan);
    }
    Ok(air)
}

/// The renderer's parts that draw the frame's own passes: the view and the UI into the output, and
/// the UI into the other windows.
struct Presenter<'a> {
    /// What the output shows. The other windows show SDR.
    light: OutputLight,
    passes: &'a mut Passes,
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
                let (look, light) = (shown.look, self.light);
                (self.passes.tonemap).draw(&mut pass, viewport, shown.sources, look, light);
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
                    pass: &self.passes.view,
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
            (self.passes.ui).draw(&mut pass, ui, self.light, view.as_ref())?;
            pass.end_label();
        }
        drop(pass);
        let drawn = (self.window_keys.iter())
            .filter_map(|key| windows.iter().find(|(drawn, _)| drawn == key));
        for (&window, (_, ui)) in self.window_passes.iter().zip(drawn) {
            // The view shows only in the main window.
            if let Some(mut pass) = frame.render(window) {
                self.passes.ui.draw(&mut pass, ui, OutputLight::SDR, None)?;
            }
        }
        self.passes.ui.free_textures();
        Ok(())
    }
}

/// Outcome of attempting a full world frame before deciding whether to fall back to canvas/UI.
enum WorldAttempt {
    /// The world frame rendered (`true`) or had no acquirable swapchain image (`false`).
    Done(bool),
    /// A pre-acquire GPU out-of-memory error occurred; all staged resources are rolled back.
    OutOfMemory(Error),
}

/// Read-only per-frame context computed once before world or fallback rendering.
struct FrameInputs<'a> {
    altitude: Viewpoint,
    light_summary: LightSummary,
    ui: Option<&'a EguiFrame<'a>>,
    windows: &'a [(u64, EguiFrame<'a>)],
    number: u64,
    drawing: u64,
    casters_unsteady: bool,
    had_uploads: bool,
    had_uploads_assets: bool,
    settled: bool,
    unjittered: Mat4,
    has_view: bool,
    most: [u32; 2],
    rendered: [u32; 2],
    spatial: bool,
}

impl Renderer {
    /// Rolls back all staged pre-acquire allocations while preserving committed active state.
    fn rollback_pre_acquire(&mut self, particles_skipped: bool) {
        self.carried.rollback();
        self.passes.ui.rollback_textures();
        self.passes
            .meshes
            .rollback_written_textures(self.frames.submitted());
        if particles_skipped {
            self.passes.particles.skipped();
        }
    }

    /// Executes pass-level deferred releases immediately after [`Frames::begin`] succeeds.
    fn apply_pass_releases(
        passes: &mut Passes,
        bounce_settling: &mut bool,
        releases: DeferredReleases,
    ) {
        if releases.taa_forget {
            passes.taa.forget();
        }
        if releases.dof_coc_forget {
            passes.depth_of_field.forget();
        }
        if releases.bounce_inactive {
            if let Some(pass) = &mut passes.bounce_light {
                pass.inactive();
            }
            *bounce_settling = false;
        }
        if releases.particles {
            passes.particles.forget();
        }
        if releases.casters {
            passes.meshes.casters_forgotten();
        }
    }

    /// Installs any staged offscreen output replacement after `frame.submit()` releases borrows.
    fn commit_pending_offscreen(&mut self) {
        if let Some(staged) = self.carried.pending_offscreen.take()
            && let Output::Offscreen(image, ..) = &mut self.output
        {
            *image = staged;
        }
    }

    /// Format of the output target that this frame will render into (staged offscreen if present).
    fn active_output_format(&self) -> gg_gpu::Format {
        self.carried
            .pending_offscreen
            .as_ref()
            .map_or_else(|| self.output.format(), ColorImage::format)
    }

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
        let mut data = self.rebased(data);
        let light_summary = LightSummary::scan(data.lights);
        // egui sends each texture change once, so changes wait for a frame that renders.
        for (_, window) in windows.iter_mut() {
            self.passes.ui.queue(window);
        }
        if let Some(ui) = &mut ui {
            self.passes.ui.queue(ui);
        }
        let ui = ui.as_ref();
        // The frame about to begin. One with nothing to render into begins none, and the next has
        // the same number.
        let number = self.frames.submitted() + 1;
        let drawing = number - self.kept_view.shown();
        // Whether a caster may change this frame by more than the scene's changes tell: the
        // uploads bring something, or a mesh is still on its way to the GPU.
        let casters_unsteady =
            data.uploads.changes_casters() || self.passes.meshes.casters_stream();
        self.passes.meshes.casters_read(data.uploads);
        let had_uploads = !data.uploads.is_empty();
        let had_uploads_assets = data.uploads.uploads_assets();
        // What stands in a scene that a cut may swap for another, whose bounced light is then put by.
        let swaps = self.carried.bounce.cuts()
            && self.carried.bounce.holds()
            && (self.passes.meshes).scene_may_be_replaced(&data.uploads.scene);
        let stood = swaps.then(|| self.passes.meshes.standing());
        // CPU-side scene, shader, mesh, material, and kept-sprite updates run before the retry
        // check so leaving a scene or removing entities immediately eases `WorldDemand`.
        let shader_or_scene_changed = match self.passes.meshes.add_shaders(data.uploads, number) {
            Ok(changed) => changed,
            Err(error) => {
                let (skips, most) = (&mut self.skips, self.most_skipped);
                return skipped(&mut self.frames, skips, most, number, error);
            }
        };
        let installed = self.passes.meshes.install_asked();
        self.carried.bounce.stirred(self.passes.meshes.stirred());
        if self.passes.meshes.scene_replaced() {
            self.carried.bounce.elsewhere();
            if let (Some(stood), Some(pass)) = (stood, &mut self.passes.bounce_light) {
                let (meshes, stands) = (&self.passes.meshes, self.passes.meshes.standing());
                let most = bounce_light::most_places(self.device.memory_budget());
                let ahead = (data.viewpoint.rotation * Vec3::NEG_Z).as_dvec3();
                let view = (data.viewpoint.position, ahead);
                let images = &mut self.carried.bounce;
                pass.changes_scene(images, meshes, (&stood, &stands), view, most);
            }
        }
        self.passes
            .meshes
            .apply_cpu_uploads(data.uploads, number, self.frames.finished());
        (self.carried.bounce).meshes_gone(self.passes.meshes.meshes_gone());
        if self.passes.meshes.short_of_memory()
            || (self.passes.traced.as_ref()).is_some_and(TracedScene::short_of_memory)
        {
            self.carried.bounce.forget_places();
        }
        let changed = shader_or_scene_changed
            || installed
            || had_uploads
            || !data.uploads.is_empty()
            || !self.passes.meshes.streaming().is_empty();
        // A blurred view isn't kept while bounce light settles.
        let drawn_at = self.dynamic_scale.last(data.render_scale.min(1.0));
        let settled = (self.kept_view).settled(&data, drawn_at, changed || self.bounce_settling);
        self.capped.warn(data.draws, data.canvas);
        // Every frame, rendered or not, so a viewpoint that can't project always panics. A view
        // without an area draws nothing, so its aspect ratio doesn't matter.
        let [width, height] = data.viewport.size;
        let unjittered = data.viewpoint.view_projection(data.viewport.aspect());
        let has_view = width > 0 && height > 0;
        // What the view renders at before it's upscaled to its own size. A view drawn below its
        // size under TAA is upscaled by the resolve; otherwise by the upscale pass, which the kept
        // view's frame drew last. The data's antialiasing decides that, because a frame showing
        // the kept view decides none.
        let most = upscale::rendered(data.viewport.size, data.render_scale);
        let rendered = match data.frame_time.filter(|_| has_view && keeps_to_time(&data)) {
            Some(time) => {
                let scale = data.render_scale.min(1.0);
                // A view that's kept, or that nobody sees, says nothing of what one costs to draw.
                let scale = if settled || self.view_hidden {
                    self.dynamic_scale.last(scale)
                } else {
                    let (gpu, now) = (self.frames.gpu_time(), Instant::now());
                    let bursts = (self.passes.bounce_light.as_ref())
                        .is_some_and(|light| light.bursts(number));
                    (self.dynamic_scale).next(number, scale, time, gpu, now, bursts)
                };
                gg_core::plot!("render scale", f64::from(scale));
                upscale::rendered(data.viewport.size, scale)
            }
            None => {
                self.dynamic_scale.forget();
                most
            }
        };
        let spatial = rendered != data.viewport.size && data.antialiasing != Antialiasing::Taa;
        let has_fallback_ui =
            (has_view && !data.canvas.is_empty()) || ui.is_some() || !windows.is_empty();
        let demand = WorldDemand::capture(&data, &self.passes.meshes, rendered, self.traces);
        let try_world =
            !has_fallback_ui || self.carried.world_fallback.should_retry(demand, data.cut);

        if try_world {
            let inputs = FrameInputs {
                altitude,
                light_summary,
                ui,
                windows,
                number,
                drawing,
                casters_unsteady,
                had_uploads,
                had_uploads_assets,
                settled,
                unjittered,
                has_view,
                most,
                rendered,
                spatial,
            };
            match self.render_world_frame(&mut data, &inputs)? {
                WorldAttempt::Done(rendered) => return Ok(rendered),
                WorldAttempt::OutOfMemory(error) => {
                    self.carried.bounce.forget_places();
                    if !has_fallback_ui {
                        let (skips, most) = (&mut self.skips, self.most_skipped);
                        return skipped(&mut self.frames, skips, most, number, error);
                    }
                    // Discard staged world tables so fallback holds no unused world allocations.
                    self.passes.meshes.discard_world_staged();
                    if let Some(traced) = &mut self.passes.traced {
                        traced.discard_staged();
                    }
                    let (should_warn, evict) = self.carried.world_fallback.record_oom(demand);
                    if should_warn {
                        warn!(
                            code = codes::RENDERER_WORLD_SKIPPED.as_str(),
                            frame = number,
                            "World didn't fit in GPU memory ({error:#}); drawing canvas and UI \
                             without world until memory frees"
                        );
                    }
                    self.frames.settle()?;
                    if evict {
                        self.carried.release_world_images();
                        self.passes.taa.forget();
                        self.passes.depth_of_field.forget();
                        self.passes.meshes.casters_forgotten();
                        self.passes.particles.forget();
                        self.bounce_settling = false;
                        if let Some(pass) = &mut self.passes.bounce_light {
                            pass.inactive();
                        }
                        self.frames.settle()?;
                    }
                }
            }
        }
        self.render_canvas_fallback(&mut data, ui, windows, number, has_view)
    }

    /// Attempts a full world frame, routing any pre-acquire GPU OOM to rollback and
    /// [`WorldAttempt::OutOfMemory`] while propagating non-OOM errors immediately.
    fn render_world_frame(
        &mut self,
        data: &mut RenderData<'_>,
        inputs: &FrameInputs<'_>,
    ) -> Result<WorldAttempt> {
        let FrameInputs {
            altitude,
            ref light_summary,
            ui,
            windows,
            number,
            drawing,
            casters_unsteady,
            had_uploads,
            had_uploads_assets,
            settled,
            unjittered,
            has_view,
            most,
            rendered,
            spatial,
        } = *inputs;
        let mut releases = DeferredReleases::default();
        let mut planned_particles = false;
        macro_rules! pre_acquire {
            ($expr:expr) => {
                match $expr {
                    Ok(val) => val,
                    Err(error) => {
                        let skippable = is_skippable_oom(&self.frames, &error);
                        self.rollback_pre_acquire(planned_particles && skippable);
                        return if skippable {
                            Ok(WorldAttempt::OutOfMemory(error))
                        } else {
                            Err(error)
                        };
                    }
                }
            };
        }

        let pixels_shown = pre_acquire!(self.pixels_of(data, has_view));
        let light = pre_acquire!(self.output_light(data.display.hdr));
        let facts = Facts {
            rendered,
            settled,
            kept_held: (self.frames).holds(plan::blurred_view(spatial), data.viewport.size),
            picks_waiting: self.picks.wait(),
            pixels_shown: pixels_shown.is_some(),
            ui_paints_view: ui.is_some_and(EguiFrame::draws_view),
            traces: self.traces,
            hdr_output: light.hdr(),
        };
        let decided = decide(data, facts);
        let path_traced = decided.path_traced.is_some();
        // Path tracing skips upscaling; IDs-only raster renders directly at the view's size.
        let [most, rendered] = if path_traced {
            [data.viewport.size; 2]
        } else {
            [most, rendered]
        };
        let renders_view = decided.shows == Shows::View;
        let Passes {
            meshes, outlined, ..
        } = &mut *self.passes;
        match data.outline.filter(|_| renders_view) {
            Some(outline) if outline.shows() => {
                meshes.gather_outlined(outline.ids, data.draws, outlined);
            }
            _ => outlined.clear(),
        }
        let outlines = (!outlined.is_empty()).then(|| !outlined.shaded.is_empty());
        let shows_kept = decided.shows == Shows::Kept;
        let antialiased = decided.antialiasing == Antialiasing::Taa;
        let Ready {
            jitter,
            view_projection,
            taa_fresh,
            dof_coc,
            dof_coc_fresh,
            atmosphere,
            sky,
            effects,
        } = pre_acquire!(self.ready(
            data,
            &decided,
            &altitude,
            light_summary,
            unjittered,
            most,
            rendered,
            drawing,
            had_uploads,
            &mut releases,
        ));
        // The image sky's sun lights from the first frame the image shows, shadowing as far as the
        // brightest directional light would.
        let image_sun = sky.and_then(|(source, luminance)| {
            let reach = light_summary.shadow_caster.map(|(_, _, distance)| distance);
            Some(source.sun()?.light(luminance, reach))
        });
        let EffectiveLights {
            sun_override,
            caster: effective_caster,
            fog_sun,
            has_lights: has_shining_lights,
        } = effective_lights(light_summary, atmosphere.as_ref(), image_sun);
        if renders_view {
            self.passes.lighting.order(
                data.lights,
                sun_override,
                effective_caster,
                &data.viewpoint,
                data.origin,
                data.forgets_history(),
            );
            if path_traced {
                releases.particles = true;
            }
        } else if !shows_kept {
            // The pool goes undeclared, so the graph lets go of it, unless the graph holds it.
            releases.particles = true;
        }
        // The shadows' cascades, where the view renders without path tracing, a light casts and
        // something casts: each placed in its kept map, with what the frame draws of the map. A
        // view rendered without shadows lets the maps go.
        let cascades = ((renders_view && !path_traced)
            .then(|| self.passes.lighting.caster())
            .flatten())
        .filter(|_| self.passes.meshes.casts(data.draws))
        .and_then(|caster| {
            let aspect = data.viewport.aspect();
            let sized = self.passes.lighting.caster_sized();
            Cascades::fit(caster, sized, &data.viewpoint, aspect, data.shadow_quality)
        });
        let shadow_lod = LodView::new(&unjittered, rendered);
        // The lamps' shadows, alike: each point and spot light that casts, in its kept tiles.
        let lamps_cast = renders_view
            && !path_traced
            && self.passes.lighting.lamps_cast()
            && self.passes.meshes.casts(data.draws);
        if lamps_cast {
            self.passes.meshes.find_lamp_movers(data.draws);
        }
        let lamp_casters = std::mem::take(&mut self.passes.meshes.lamp_casters);
        let moved = (cascades.is_some() || lamps_cast)
            .then(|| self.passes.meshes.casters_moved(data.draws, shadow_lod))
            .flatten()
            .filter(|_| !casters_unsteady);
        let lamped = lamps_cast && {
            // As the last frame adapted it: this one's metering comes back once it has begun.
            let adapting = &self.adapting[usize::from(data.from_viewport)];
            let exposure = adapting.scale(data.auto_exposure).unwrap_or(data.exposure);
            let seen = lamps::Seen {
                clip_from_world: unjittered,
                lod: shadow_lod,
                eye: data.viewpoint.position.as_vec3(),
                origin: data.origin,
                exposure,
                quality: data.shadow_quality,
                cut: data.forgets_history(),
            };
            let lights = self.passes.lighting.lights_mut();
            (self.carried.lamps).plan(lights, &seen, moved, lamp_casters.movers())
        };
        if !lamps_cast {
            self.passes.lighting.uncast_lamps();
        }
        let shadowed = match cascades {
            Some(mut cascades) => {
                let fresh = pre_acquire!(
                    self.carried
                        .shadows
                        .prepare(&self.device, cascades.map_size())
                );
                if fresh {
                    releases.casters = true;
                }
                let steps =
                    (self.carried.shadows.cache).plan(&mut cascades, moved.filter(|_| !fresh));
                // The moving maps are made once something moves over a still map.
                if steps.iter().any(|step| step.moving.is_some()) {
                    pre_acquire!(self.carried.shadows.prepare_moving(&self.device));
                }
                Some((cascades, steps))
            }
            None => {
                if renders_view {
                    releases.shadows = true;
                    releases.casters |= !lamped;
                }
                None
            }
        };
        self.passes.meshes.lamp_casters = lamp_casters;
        if lamped {
            let work = &mut self.passes.lamp_work;
            std::mem::swap(work, &mut self.carried.lamps.work);
            (self.passes.meshes).find_lamp_casters(data.draws, &work.still, &work.moving);
            let moving = self.carried.lamps.moves();
            pre_acquire!((self.carried.lamps).prepare(&self.device, data.shadow_quality, moving));
        } else if renders_view {
            releases.lamps = self.carried.lamps.rest();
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
        graph.stage("sky");
        let output = graph.target(0);
        let size = data.viewport.size;
        // The images frames carry, as the targets after the windows'.
        let bound = Bound {
            windows: windows_drawn,
            taa: if !path_traced && antialiased {
                self.carried.taa.target_count()
            } else {
                0
            },
            dof_coc: !path_traced && dof_coc,
            reflections: if !path_traced && effects.reflected.is_some() {
                self.carried.reflections.target_count()
            } else {
                0
            },
            ao: !path_traced && effects.occluded.is_some(),
            near: !path_traced && effects.near.is_some(),
            tables: atmosphere.is_some(),
            sky_light: self.carried.prefilters(sky),
            fog: !path_traced && effects.volumed,
            bounce: !path_traced && effects.bounced.is_some(),
            lamps: lamped,
            moving_lamps: lamped && self.carried.lamps.moves(),
            shadows: !path_traced && shadowed.is_some(),
            moving_shadows: !path_traced
                && shadowed
                    .is_some_and(|(_, steps)| steps.iter().any(|step| step.moving.is_some())),
        };
        let ways = || data.viewpoint.ways_from_clip(data.viewport.aspect());
        let air = atmosphere.as_ref().map(|seen| seen.data(ways()));
        let Planned {
            bound,
            firsts,
            tables,
            plan,
            held,
        } = pre_acquire!(self.carried.plan(&self.device, graph, bound, air, sky));
        let full_raster = renders_view && !path_traced;
        let partial_before = self
            .passes
            .traced
            .as_ref()
            .is_some_and(TracedScene::is_partial);
        let streaming_empty_before = !had_uploads_assets
            && !self.assets_expected
            && self.passes.meshes.streaming().is_empty();
        let bounce_input = effects.bounced.map(|light| {
            let pass = (self.passes.bounce_light.as_ref()).expect("made as the frame decided it");
            // Only perspective frames take bounce light.
            let width = match data.viewpoint.projection {
                Projection::Perspective { fov, .. } => {
                    2.0 * f64::from(libm::tanf(fov / 2.0)) * f64::from(data.viewport.aspect())
                }
                Projection::Orthographic { .. } => 0.0,
            };
            let lit = bounce_light::StaticInputs {
                draws: data.draws,
                lights: self.passes.lighting.lights(),
                sky,
                sky_prefiltered: false,
                atmosphere: data.atmosphere,
            };
            let (meshes, emission) = (&self.passes.meshes, data.emission_exposure());
            let seen = bounce_light::Seen {
                number,
                origin: data.origin,
                eye: data.viewpoint.position,
                elsewhere: self.carried.bounce.cuts() && pass.lit_anew(meshes, lit, emission),
                width,
                cut: data.forgets_probes(),
                has_sky: sky.is_some(),
            };
            pass.prepare_frame(
                &self.carried.bounce,
                light,
                seen,
                firsts.bounce,
                partial_before,
                streaming_empty_before,
            )
        });
        let glassy = full_raster
            && !view_mode::shading(data.view_mode)
            && self.passes.meshes.passes_light(data.draws);
        let bends = full_raster
            && !view_mode::shading(data.view_mode)
            && self.passes.meshes.bends(data.draws);
        let rough_glass = glassy
            && self
                .passes
                .meshes
                .rough_glass(data.draws, &data.uploads.materials);
        let viewing = Viewing {
            size: rendered,
            most,
            view_size: size,
            post_size: if antialiased { size } else { rendered },
            upscaled: decided.upscaled,
            ids_read: decided.ids_read,
            picks_read: decided.picks_read,
            outlines,
            number: drawing,
            unjittered,
            lod: shadow_lod,
            view_projection,
            jitter,
            antialiased,
            smaa: decided.antialiasing == Antialiasing::Smaa,
            image_shown: decided.image_shown,
            path_traced: decided.path_traced,
            uses_queries: self
                .passes
                .traced
                .as_ref()
                .is_some_and(TracedScene::uses_queries),
            raster_skipped: decided.raster_skipped,
            ids_only: decided.ids_only,
            emitter_room: self
                .passes
                .traced
                .as_ref()
                .map_or(1, TracedScene::emitter_room),
            baking: self.passes.traced.as_ref().map_or(0, TracedScene::baking),
            read_light: self.read_light && !data.read_view,
            atmosphere,
            fog_sun,
            image_sun: image_sun.is_some(),
            sky,
            tables: &tables,
            plan: &plan,
            held,
            fogged: full_raster && data.fog.is_some_and(|fog| fog.shows()),
            fog_volume: effects.volumed.then(|| {
                let reach = data.fog.map_or(0.0, |fog| fog.volume);
                // Bounce light says how much of the sky the air sees, unless no light may reach its
                // probes. Else only what casts shadows covers the fog.
                let probed = bounce_input.is_some();
                let known = probed && (sky.is_some() || has_shining_lights);
                let cover = (!known && self.passes.meshes.casts(data.draws))
                    .then(|| fog::Cover::fit(data.viewpoint.position, data.origin, reach));
                let air = fog::Air { probed, cover };
                let forgets = data.forgets_history();
                (self.carried.fog).volumed(firsts.fog, drawing, most, reach, forgets, air)
            }),
            fog_first: firsts.fog,
            bounce: bounce_input,
            occlusion_found: self.carried.ao_found,
            visibility_buffer: self.visibility_buffer,
            glassy,
            bends,
            rough_glass,
            splits: glassy && self.passes.meshes.splits(data.draws),
            occluded: effects.occluded,
            occluded_against: effects.occluded_against,
            occlusion_size: effects.occlusion_size,
            reflected: effects.reflected,
            traced: effects.traced,
            lobes: self.carried.reflections.lobes(drawing),
            rt_reflections: effects.rt_reflections,
            resolved: firsts.taa,
            taa_fresh,
            dof_coc,
            dof_coc_fresh,
            dof_coc_first: firsts.dof_coc,
            reflections_first: firsts.reflections,
            occlusion_first: firsts.ao,
            near: effects.near,
            near_first: firsts.near,
            light,
            sdr_kept: decided.sdr_kept,
            hdr_kept: decided.hdr_kept,
        };
        let shadowed = shadowed.map(|(cascades, steps)| Shadowed {
            cascades,
            steps,
            first: firsts.shadows,
            moving_first: firsts.moving_shadows,
            passing: self.passes.meshes.passes_light(data.draws),
        });
        let work = &self.passes.lamp_work;
        let extent = |draws: &[lamps::FaceDraw]| (!draws.is_empty()).then(|| lamps::extent(draws));
        let lamp_tiles = lamped.then(|| Lamped {
            first: firsts.lamps,
            moving: bound.moving_lamps,
            still: extent(&work.still),
            movers: extent(&work.moving),
            faces: work.faces.len(),
            size: lamps::Lamps::size(data.shadow_quality),
            scratch: lamps::Lamps::scratch(data.shadow_quality),
        });
        let planned = match decided.shows {
            Shows::View => {
                let planner = plan::Planner {
                    graph,
                    passes: &mut self.passes,
                    missing: &mut self.missing,
                    images: &mut self.images,
                };
                let view =
                    planner.plan_view(data, &viewing, shadowed.as_ref(), lamp_tiles.as_ref());
                // The kept maps and bounce light's probe atlases are targets, which the graph
                // doesn't list.
                if let (true, Some(shadowed)) = (data.list_images, &shadowed) {
                    let names = shadowed.cascades.names().iter();
                    self.images.extend(names.map(|&name| crate::FrameImage {
                        name,
                        kind: gg_gpu::ImageKind::Depth,
                        size: shadowed.cascades.map_size(),
                    }));
                }
                if data.list_images
                    && matches!(
                        &view.raster,
                        ViewRaster::Full(FullRaster {
                            before: Before {
                                bounce: Some(_),
                                ..
                            },
                            ..
                        })
                    )
                {
                    self.images.extend(
                        plan::BOUNCE_IMAGES.map(|(name, kind, size)| crate::FrameImage {
                            name,
                            kind,
                            size,
                        }),
                    );
                }
                ViewPlan::View(view)
            }
            Shows::Kept => ViewPlan::Kept(plan::plan_kept(
                graph,
                &mut self.missing,
                data,
                &viewing,
                spatial,
            )),
            Shows::Pixels => {
                ViewPlan::Pixels(pixels_shown.expect("the frame shows pixels only if they show"))
            }
            Shows::Nothing => ViewPlan::Nothing,
        };
        planned_particles = matches!(
            &planned,
            ViewPlan::View(ViewPasses {
                raster: ViewRaster::Full(_),
                ..
            })
        );
        let finish = match &planned {
            ViewPlan::View(view) => Some(&view.finish),
            ViewPlan::Kept(kept) => Some(&kept.finish),
            ViewPlan::CanvasOnly(_) | ViewPlan::Pixels(_) | ViewPlan::Nothing => None,
        };
        let clear = light.cleared(data.clear_color);
        let window_passes = &mut self.window_passes;
        let frame_pass = match finish {
            Some(finish) => plan::plan_frame(
                graph,
                output,
                clear,
                finish.shows(),
                windows_drawn,
                window_passes,
            ),
            None => plan::plan_frame(
                graph,
                output,
                clear,
                std::iter::empty(),
                windows_drawn,
                window_passes,
            ),
        };
        // Compiles any missing lazy passes, format pipelines, or shader variants in parallel
        // before anything is acquired. Steady-state frames take the zero-allocation fast path.
        let output_format = self.active_output_format();
        pre_acquire!(
            prepare::Preparer {
                device: &self.device,
                passes: &mut self.passes,
                output_format,
                window_keys: &self.window_keys,
                windows: &self.windows,
                visibility_buffer: self.visibility_buffer,
            }
            .prepare_pipelines(
                data,
                &decided,
                &viewing,
                light_summary,
                &planned,
                finish,
                ui,
                windows,
                effects.bounce_retained,
                had_uploads_assets,
            )
        );
        // Room for what the world can grow is found before anything is acquired. So a frame that
        // GPU memory has no room for is skipped whole, rather than failing midway.
        pre_acquire!(self.passes.meshes.prepare_tables_and_uploads(
            data.uploads,
            data.draws,
            data.canvas,
            false,
            self.frames.submitted(),
        ));
        let (has_before_traced, planned_bounce_state) = match &planned {
            ViewPlan::View(ViewPasses {
                raster: ViewRaster::Full(FullRaster { before, .. }),
                ..
            }) => (
                before.traced.is_some(),
                before.bounce.as_ref().map(|plan| *plan.state()),
            ),
            _ => (false, None),
        };
        let (early, depth_shared) = match &planned {
            ViewPlan::View(ViewPasses {
                raster: ViewRaster::Full(full),
                ..
            }) => {
                let early = full.drawn.opaque.early().is_some();
                let first = matches!(full.drawn.opaque, Opaque::DepthFirst { .. });
                let apart =
                    (full.before.cull.as_ref()).is_some_and(CullPlan::by_indices_without_normals);
                (early, [first || early && !apart, first])
            }
            _ => (false, [false; 2]),
        };
        let traces_paths = decided.path_traced == Some(true);
        if (traces_paths || has_before_traced)
            && let Some(traced) = &mut self.passes.traced
        {
            pre_acquire!(traced.prepare_tables(&self.passes.meshes, data.draws));
        }
        pre_acquire!(self.passes.ui.prepare_textures());

        let (total_bytes, largest_upload) = arena_bytes(
            data,
            &planned,
            &self.passes,
            ui,
            &self.window_keys,
            windows,
            false,
        );
        self.frames.reserve_sized(total_bytes, largest_upload);
        let others = (self.window_keys.iter().zip(&mut self.windows))
            .filter(|(key, _)| has_ui(key))
            .map(|(_, swapchain)| Target::Swapchain(swapchain));
        // The noise the occlusion uses, from the history. It's read before the frame takes the
        // history's images.
        let occlusion_noise = self.carried.ao.noise(unjittered);
        let occlusion_before = self.carried.ao.drawn_before(rendered);
        let pending_pixels = self.carried.pending_pixels.take();
        let targets = self.carried.targets(bound, &mut self.output, others);
        let mut frame = {
            // Taken apart whole, so a frame that failed to begin borrows the frames no more.
            let begun = self.frames.begin(targets, &self.graph);
            let (begun, failed) =
                begun.map_or_else(|error| (None, Some(error)), |begun| (begun, None));
            if let Some(error) = failed {
                drop(begun);
                drop(pending_pixels);
                let skippable = is_skippable_oom(&self.frames, &error);
                self.rollback_pre_acquire(planned_particles && skippable);
                return if skippable {
                    Ok(WorldAttempt::OutOfMemory(error))
                } else {
                    Err(error)
                };
            }
            if begun.is_none() {
                drop(begun);
                drop(pending_pixels);
                self.rollback_pre_acquire(false);
                // The births the frame planned aren't written. One that shows a kept view planned
                // none, and the graph still holds the pool.
                if planned_particles {
                    self.passes.particles.forget();
                }
                return Ok(WorldAttempt::Done(false));
            }
            begun.expect("checked Some above")
        };
        // Commit pass-level state and pixel texture now that `Frames::begin` succeeded.
        self.skips = 0;
        if let Some(texture) = pending_pixels {
            self.pixels = Some((texture, false));
        }
        Self::apply_pass_releases(&mut self.passes, &mut self.bounce_settling, releases);

        let (picks, adapting) = (&mut self.picks, &mut self.adapting);
        read_back(&frame, picks, &self.counted, &mut self.drawn, adapting);
        let bounce_readbacks = bounce_light::Readbacks::from_frame(&frame);
        // Reports an image sky's sun once per showing, after `Frames::begin` succeeds so skipped
        // frames neither suppress nor duplicate the log.
        if let Some((source, luminance)) = sky {
            self.sky_sun.report_once(&source, luminance, light_summary);
        }
        // What lit shading multiplies light by in this frame, as its view's exposure adapts.
        let adapting = &mut self.adapting[usize::from(data.from_viewport)];
        let settling = self.bounce_settling || !self.passes.meshes.streaming().is_empty();
        let exposure = adapting.step(
            data.auto_exposure,
            data.exposure,
            number,
            data.time,
            data.forgets_history(),
            settling,
        );
        self.exposed = exposure;
        debug_assert_eq!(number, frame.number(), "the frame begun is the one planned");
        self.passes.meshes.upload(
            &mut frame,
            data.uploads,
            data.draws,
            data.canvas,
            data.sky.map(|sky| sky.texture),
        )?;
        let has_bounce_plan = planned_bounce_state.is_some();
        let skin_buffer = match &planned {
            ViewPlan::View(view) => view.skin.as_ref().map(SkinPlan::buffer),
            ViewPlan::Kept(_)
            | ViewPlan::CanvasOnly(_)
            | ViewPlan::Pixels(_)
            | ViewPlan::Nothing => None,
        };
        // What rays trace, gathered once for paths and before-view tracing passes alike.
        let gathered = match &mut self.passes.traced {
            Some(traced) if traces_paths || has_before_traced => {
                let bakes = traces_paths && !self.passes.meshes.uploaded();
                let gathered = traced.gather(
                    &mut frame,
                    &mut self.passes.meshes,
                    &self.passes.skinning,
                    skin_buffer,
                    data.draws,
                    bakes,
                )?;
                Some(gathered)
            }
            _ => None,
        };
        let (trace_plan, bounce_traced) = match &planned {
            ViewPlan::View(view) => (
                view.finish.trace.as_ref(),
                match &view.raster {
                    ViewRaster::Full(full) => full.before.traced.as_ref(),
                    ViewRaster::None | ViewRaster::IdsOnly(_) => None,
                },
            ),
            _ => (None, None),
        };
        if let (Some(trace_plan), Some(trace), Some(traced), Some(gathered)) = (
            trace_plan,
            &mut self.passes.trace,
            &mut self.passes.traced,
            gathered,
        ) {
            // An image sky's sun lights paths from the sky's image, not as a light. `Lighting::order`
            // puts it first among the lights.
            let lights = self.passes.lighting.lights();
            let lights = &lights[usize::from(image_sun.is_some()).min(lights.len())..];
            let cycles_layers = match &mut self.cycles_layers {
                Some(layers) => layers.written(&mut frame)?,
                None => 0,
            };
            let seen = trace::Seen {
                number,
                size,
                clip_from_world: unjittered,
                lights,
                sky: sky.map(|(_, luminance)| luminance),
                prefiltered: plan.is_some(),
                turn: sky.map_or(0.0, |(source, _)| source.turn()),
                exposure,
                emission_exposure: data.emission_exposure(),
                uploaded: self.passes.meshes.surfaces_uploaded(),
                samples: decided.samples,
                bounces: decided.bounces,
                glass_as_cycles: self.glass_as_cycles,
                cycles_layers,
                coated: self.passes.meshes.has_clearcoats(),
                cloth: self.passes.meshes.has_cloth(),
                lights_as_cycles: self.lights_as_cycles,
                fog: data.fog.filter(fog::Fog::shows),
                gpu_time: frame.gpu_time(),
            };
            trace.prepare(&frame, trace_plan, gathered, traced, &seen)?;
        } else if let (true, Some(traced), Some(gathered)) =
            (has_bounce_plan, &mut self.passes.traced, gathered)
        {
            let uploaded = self.passes.meshes.surfaces_uploaded();
            let new_tree = bounce_traced.is_some_and(|plan| plan.has_new_tree(&frame));
            traced.prepare_emitters(number, gathered, uploaded, new_tree);
        }
        let has_emitters = self
            .passes
            .traced
            .as_ref()
            .is_some_and(|traced| traced.emitter_count() > 0);
        let bounce_lit = has_bounce_plan && (sky.is_some() || has_shining_lights || has_emitters);
        let partial_after = self
            .passes
            .traced
            .as_ref()
            .is_some_and(TracedScene::is_partial);
        let streaming_empty_after =
            !self.assets_expected && self.passes.meshes.streaming().is_empty();
        self.passes.ui.write_textures(&mut frame)?;
        if let Some(smaa) = &mut self.passes.smaa {
            smaa.write_textures(&mut frame)?;
        }
        let air = record_sky(
            &mut frame,
            &tables,
            &plan,
            self.passes.atmosphere.as_ref(),
            self.passes.sky.as_ref(),
        )?;
        // Whether the frame keeps the view's colors for the next frame's reflections, and whether
        // it accumulates its ambient occlusion for the next frame. Both are noted once it's
        // submitted, as is whether it leaves the pace of the next frame's reflection rays.
        let (keeps, accumulates, gathers, paces) = match &planned {
            ViewPlan::View(view) => match &view.raster {
                ViewRaster::Full(full) => (
                    full.post.keep.is_some(),
                    (full.drawn.opaque.early())
                        .and_then(|early| early.ao.as_ref())
                        .map(|plan| plan.found(full.drawn.light.as_ref().map(|_| unjittered))),
                    (full.drawn.opaque.early()).is_some_and(|early| early.near.is_some()),
                    (full.drawn.opaque.early())
                        .and_then(|early| early.reflections.as_ref())
                        .is_some_and(reflections::Plan::has_rt),
                ),
                ViewRaster::None | ViewRaster::IdsOnly(_) => (false, None, false, false),
            },
            ViewPlan::Kept(_)
            | ViewPlan::CanvasOnly(_)
            | ViewPlan::Pixels(_)
            | ViewPlan::Nothing => (false, None, false, false),
        };
        let recorder = Recorder {
            passes: &mut self.passes,
            view_read: &mut self.view_read,
            light_read: &mut self.light_read,
            picks: &mut self.picks,
        };
        // What the view shows, the area it covers, what its unculled draws drew, and whether the
        // frame culled any.
        let (counts, shown, culled) = match planned {
            ViewPlan::View(view) => {
                let grading = upload_grading(&mut frame, view.finish.grades, &data.color_grading)?;
                let shown = view.finish.shown_as(grading);
                let inputs = record::ViewInputs {
                    data,
                    viewing: &viewing,
                    exposure,
                    air,
                    occlusion_noise,
                    occlusion_before,
                    bounce_lit,
                };
                let (counts, culled) = recorder.record_view(&mut frame, view, &inputs, grading)?;
                (counts, Some((shown, size)), culled)
            }
            ViewPlan::Kept(kept) => {
                let grading = upload_grading(&mut frame, kept.finish.grades, &data.color_grading)?;
                let shown = kept.finish.shown_as(grading);
                let counts =
                    recorder.record_kept(&mut frame, kept, data, &viewing, exposure, grading)?;
                (counts, Some((shown, size)), false)
            }
            ViewPlan::CanvasOnly(canvas_only) => {
                let (counts, shown) =
                    recorder.record_canvas_only(&mut frame, &canvas_only, data, size, light)?;
                (counts, Some((shown, size)), false)
            }
            ViewPlan::Pixels(pixels) => {
                if data.read_picks {
                    self.picks.take(frame.number(), None);
                }
                let shown = show_pixels(&mut frame, &mut self.pixels, pixels)?;
                (DrawCounts::default(), Some((shown, size)), false)
            }
            ViewPlan::Nothing => {
                if data.read_picks {
                    self.picks.take(frame.number(), None);
                }
                (DrawCounts::default(), None, false)
            }
        };
        // The GPU's counts come back with the frame two later, which adds them.
        self.counted[(number % 2) as usize] = (number, counts, culled);
        self.traced = (decided.path_traced == Some(true))
            .then(|| self.passes.trace.as_ref().map(TracePass::taken))
            .flatten();
        let presenter = Presenter {
            light,
            passes: &mut self.passes,
            window_keys: &self.window_keys,
            window_passes: &self.window_passes,
        };
        presenter.present(&mut frame, frame_pass, shown, data.viewport, ui, windows)?;
        frame.submit()?;
        // Commit staged offscreen output, staged carried replacements, and deferred carried
        // releases now that `frame` has released its target borrows.
        self.commit_pending_offscreen();
        self.carried.commit();
        releases.apply_carried(&mut self.carried);
        if self.carried.world_fallback.recovered() {
            info!("World resumed after GPU memory recovered");
        }
        if renders_view {
            self.kept_view.drew();
            self.passes.skinning.commit(drawing, data.draws);
        } else if shows_kept {
            self.kept_view.showed();
        }
        // The maps hold the shadows this frame drew or kept.
        if let Some(shadowed) = &shadowed {
            self.carried.shadows.commit(shadowed.steps);
        }
        if lamped {
            self.carried.lamps.commit();
        }
        if shadowed.is_some() || lamped {
            self.passes.meshes.casters_drawn(data.draws, shadow_lod);
        }
        if let Some(tables) = &tables {
            self.carried.tables.made(tables);
        }
        if let Some(plan) = &plan {
            self.carried.sky_light.prefiltered(plan);
        }
        if keeps {
            let fog_sky = sky
                .filter(|_| plan.is_some() || held.is_some())
                .map(|(_, luminance)| luminance);
            let medium = reflections::KeptMedium {
                camera: data.viewpoint.position.as_vec3(),
                fog: data.fog,
                fog_sky,
                fog_sun,
                fog_volumed: effects.volumed,
                aerial_luminance: atmosphere
                    .as_ref()
                    .filter(|_| tables.is_some())
                    .map_or(0.0, atmosphere::Seen::illuminance),
                irradiance: fog_sky.is_some(),
                sky_rotation: sky.map_or(0.0, |(source, _)| source.turn()),
            };
            (self.carried.reflections).kept(drawing, rendered, unjittered, self.exposed, medium);
        } else if data.view_mode.is_some() && effects.traced.is_some_and(|(_, kept)| kept.is_some())
        {
            self.carried.reflections.carry(drawing);
        }
        if bound.reflections > 0
            && effects.traced.is_some()
            && self.carried.reflections.lobes(drawing).is_some()
        {
            let eye = data.viewpoint.position.as_vec3();
            (self.carried.reflections).resolved(
                drawing,
                rendered,
                view_projection,
                unjittered,
                eye,
                self.exposed,
                paces,
            );
            // What surfaces reflect while probes start over is mostly a sky that nothing hides. A mean
            // that holds it takes seconds to lose it, since the view it's drawn into is what the next
            // frame's rays find.
            if bounce_lit && (planned_bounce_state.as_ref()).is_some_and(|state| state.resetting())
            {
                self.carried.reflections.forget_average();
            }
        }
        if let Some(found) = accumulates {
            (self.carried.ao).accumulated(drawing, rendered, unjittered);
            self.carried.ao_found = found;
        }
        if gathers {
            let near = &mut self.carried.near;
            (near.history).accumulated(drawing, rendered, unjittered);
            near.exposure = exposure;
            let started_over =
                (self.passes.bounce_light.as_ref()).is_some_and(BounceLightPass::starts_over);
            near.steady = if started_over {
                0
            } else {
                near.steady.saturating_add(1)
            };
        }
        if effects.volumed {
            let reach = data.fog.map_or(0.0, |fog| fog.volume);
            let eye = data.viewpoint.position.as_vec3();
            (self.carried.fog).lit(drawing, most, reach, unjittered, eye, exposure);
        }
        if let (true, Some(plan_state), Some(pass)) = (
            bounce_lit,
            planned_bounce_state,
            &mut self.passes.bounce_light,
        ) {
            pass.updated(
                &mut self.carried.bounce,
                &plan_state,
                partial_after,
                streaming_empty_after,
                bounce_readbacks,
            );
            self.bounce_settling = pass.settling();
        } else if renders_view {
            if !effects.bounce_retained
                && let Some(pass) = &mut self.passes.bounce_light
            {
                pass.inactive();
            }
            // An emissive-only scene has `emitter_count() == 0` until its traced hierarchy builds;
            // keep reporting settling while building or streaming so callers don't read unlit frames.
            self.bounce_settling = has_bounce_plan && (partial_after || !streaming_empty_after);
        }
        if full_raster {
            let scale = upscale::texture_scale(rendered, size, antialiased);
            let drawing = ahead::Drawing {
                biased: self.device.ignores_anisotropic_bias() && scale != 1.0,
                visibility: self.visibility_buffer,
                early,
                depth_shared,
            };
            let loads = had_uploads_assets
                || !streaming_empty_after
                || self.passes.meshes.asked() > 0
                || self.bounce_settling;
            (self.ahead).drew(&self.device, &self.passes.meshes, drawing, loads);
        }
        self.waited = self.frames.waited();
        Ok(WorldAttempt::Done(true))
    }

    /// Renders a minimal canvas and UI frame over black when the world didn't fit in GPU memory.
    ///
    /// Falls through to [`skipped`] (respecting
    /// [`Settings::most_skipped`](crate::Settings::most_skipped)) if even the canvas and UI
    /// fallback cannot fit in GPU memory.
    fn render_canvas_fallback(
        &mut self,
        data: &mut RenderData<'_>,
        ui: Option<&EguiFrame<'_>>,
        windows: &[(u64, EguiFrame<'_>)],
        number: u64,
        has_view: bool,
    ) -> Result<bool> {
        let _zone = gg_core::zone!("canvas fallback frame");
        macro_rules! fallback_try {
            ($expr:expr) => {
                match $expr {
                    Ok(val) => val,
                    Err(error) => {
                        self.rollback_pre_acquire(false);
                        let (skips, most) = (&mut self.skips, self.most_skipped);
                        return skipped(&mut self.frames, skips, most, number, error);
                    }
                }
            };
        }

        let light = fallback_try!(self.output_light(data.display.hdr));
        let size = data.viewport.size;
        let has_ui = |key: &u64| windows.iter().any(|(drawn, _)| drawn == key);
        let windows_drawn = self.window_keys.iter().filter(|key| has_ui(key)).count();
        let ui_paints_view = ui.is_some_and(EguiFrame::draws_view);
        let hdr_output = light.hdr();
        let sdr_kept = data.read_view || (ui_paints_view && !hdr_output);
        let hdr_kept = ui_paints_view && hdr_output;

        let graph = &mut self.graph;
        if data.list_images {
            self.images.clear();
        }
        graph.clear();
        let output = graph.target(0);
        let bound = Bound::canvas_only(windows_drawn);
        let planned = if has_view && !data.canvas.is_empty() {
            ViewPlan::CanvasOnly(plan::plan_canvas_only(
                graph, data, size, sdr_kept, hdr_kept, hdr_output,
            ))
        } else {
            ViewPlan::Nothing
        };
        let clear = light.cleared([0.0, 0.0, 0.0, 1.0]);
        let window_passes = &mut self.window_passes;
        let frame_pass = match &planned {
            ViewPlan::CanvasOnly(canvas_only) => plan::plan_frame(
                graph,
                output,
                clear,
                canvas_only.shows(),
                windows_drawn,
                window_passes,
            ),
            _ => plan::plan_frame(
                graph,
                output,
                clear,
                std::iter::empty(),
                windows_drawn,
                window_passes,
            ),
        };
        let output_format = self.active_output_format();
        let canvas_only_ref = match &planned {
            ViewPlan::CanvasOnly(c) => Some(c),
            _ => None,
        };
        fallback_try!(
            prepare::Preparer {
                device: &self.device,
                passes: &mut self.passes,
                output_format,
                window_keys: &self.window_keys,
                windows: &self.windows,
                visibility_buffer: self.visibility_buffer,
            }
            .prepare_canvas_only(data, canvas_only_ref, ui, windows)
        );
        fallback_try!(self.passes.meshes.prepare_tables_and_uploads(
            data.uploads,
            data.draws,
            data.canvas,
            true,
            self.frames.submitted(),
        ));
        fallback_try!(self.passes.ui.prepare_textures());

        let (total_bytes, largest_upload) = arena_bytes(
            data,
            &planned,
            &self.passes,
            ui,
            &self.window_keys,
            windows,
            true,
        );
        self.frames.reserve_sized(total_bytes, largest_upload);
        let others = (self.window_keys.iter().zip(&mut self.windows))
            .filter(|(key, _)| has_ui(key))
            .map(|(_, swapchain)| Target::Swapchain(swapchain));
        let targets = self.carried.targets(bound, &mut self.output, others);
        let mut frame = {
            let begun = self.frames.begin(targets, &self.graph);
            let (begun, failed) =
                begun.map_or_else(|error| (None, Some(error)), |begun| (begun, None));
            if let Some(error) = failed {
                drop(begun);
                self.rollback_pre_acquire(false);
                let (skips, most) = (&mut self.skips, self.most_skipped);
                return skipped(&mut self.frames, skips, most, number, error);
            }
            if begun.is_none() {
                drop(begun);
                self.rollback_pre_acquire(false);
                return Ok(false);
            }
            begun.expect("checked Some above")
        };
        self.skips = 0;
        let (picks, adapting) = (&mut self.picks, &mut self.adapting);
        read_back(&frame, picks, &self.counted, &mut self.drawn, adapting);
        self.passes
            .meshes
            .upload_canvas_only(&mut frame, data.uploads, data.canvas)?;
        self.passes.ui.write_textures(&mut frame)?;
        let (counts, shown) = match &planned {
            ViewPlan::CanvasOnly(canvas_only) => {
                let recorder = Recorder {
                    passes: &mut self.passes,
                    view_read: &mut self.view_read,
                    light_read: &mut self.light_read,
                    picks: &mut self.picks,
                };
                let (counts, shown) =
                    recorder.record_canvas_only(&mut frame, canvas_only, data, size, light)?;
                (counts, Some((shown, size)))
            }
            _ => {
                if data.read_picks {
                    self.picks.take(frame.number(), None);
                }
                (DrawCounts::default(), None)
            }
        };
        self.counted[(number % 2) as usize] = (number, counts, false);
        let presenter = Presenter {
            light,
            passes: &mut self.passes,
            window_keys: &self.window_keys,
            window_passes: &self.window_passes,
        };
        presenter.present(&mut frame, frame_pass, shown, data.viewport, ui, windows)?;
        frame.submit()?;
        self.commit_pending_offscreen();
        self.waited = self.frames.waited();
        Ok(true)
    }

    /// The light the output shows, as the display's `hdr` asks. It sets the swapchain's HDR, or
    /// stages a resized/re-spaced offscreen image without dropping the active image until commit.
    ///
    /// Where the OS says what the display shows now, highlights roll off to that.
    fn output_light(&mut self, hdr: Option<Hdr>) -> Result<OutputLight> {
        let peak = self.display_peak();
        let hdr = hdr.map(|hdr| hdr.with_peak(peak.unwrap_or(hdr.peak)));
        let display_peak = self.display_light().peak;
        self.carried.pending_offscreen = None;
        let space = match &mut self.output {
            // What the swapchain presents from here on is what the frame's pipelines are made for.
            Output::Window(swapchain) => {
                swapchain.set_hdr(hdr.map(|hdr| hdr.light(display_peak)));
                swapchain.color_space()
            }
            Output::Offscreen(image, size, space) => {
                if image.size() != *size || image.color_space() != *space {
                    let [width, height] = *size;
                    let staged =
                        ColorImage::in_color_space(&self.device, width, height, *space, OFFSCREEN)?;
                    self.carried.pending_offscreen = Some(staged);
                }
                *space
            }
        };
        Ok(OutputLight::new(space, hdr))
    }

    /// Makes what the frame needs before it plans its passes, as `decided` says, recording any
    /// desired releases in `releases` instead of mutating live history before `Frames::begin`.
    ///
    /// That is the passes made by the first frame that uses them, TAA's history and the frame's
    /// offset, the atmosphere and sky the view shows, and its ambient occlusion and reflections.
    /// `altitude` is the world's viewpoint, which only the atmosphere reads.
    #[expect(
        clippy::too_many_arguments,
        reason = "prepares frame state from distinct per-frame inputs before planning"
    )]
    fn ready(
        &mut self,
        data: &RenderData<'_>,
        decided: &Decided<'_>,
        altitude: &Viewpoint,
        light_summary: &LightSummary,
        unjittered: Mat4,
        most: [u32; 2],
        rendered: [u32; 2],
        drawing: u64,
        had_uploads: bool,
        releases: &mut DeferredReleases,
    ) -> Result<Ready> {
        let renders_view = decided.shows == Shows::View;
        self.modes(decided);
        // A frame rendering the view without antialiasing schedules TAA's release in `releases`.
        // History staged afresh suppresses history reading via `taa_fresh` without clearing
        // `TaaPass::last` until `Frames::begin` succeeds.
        let (jitter, view_projection, taa_fresh) = if decided.antialiasing == Antialiasing::Taa {
            let offsets = taa::offsets_for(rendered, most, data.viewport.size);
            let fresh =
                (self.carried.taa).prepare(&self.device, most, data.viewport.size, offsets)?;
            if fresh {
                releases.taa_forget = true;
            }
            let jitter = taa::normalized(self.passes.taa.offset(offsets), rendered);
            (jitter, taa::jitter(jitter) * unjittered, fresh)
        } else {
            if renders_view {
                releases.taa = true;
                releases.taa_forget = true;
            }
            (Vec2::ZERO, unjittered, false)
        };
        let dof_coc = decided.antialiasing == Antialiasing::Taa
            && data.depth_of_field.is_some_and(|focus| {
                depth_of_field::Circle::new(focus, &data.viewpoint, data.viewport.size)
                    .is_some_and(|circle| circle.uses_depth())
            });
        let dof_coc_fresh = if dof_coc {
            let fresh = self
                .carried
                .dof_coc
                .prepare(&self.device, data.viewport.size)?;
            if fresh {
                releases.dof_coc_forget = true;
            }
            fresh
        } else {
            if renders_view {
                releases.dof_coc = true;
                releases.dof_coc_forget = true;
            }
            false
        };
        let atmosphere = (data.atmosphere.filter(|_| renders_view))
            .map(|atmosphere| atmosphere::Seen::new(atmosphere, light_summary, altitude));
        // The source is the atmosphere, for a sun of illuminance 1, or the image sky while its slot
        // shows its own image. The image sky comes with that image's size and how many times the
        // slot has changed image.
        let sky = match &atmosphere {
            Some(seen) => Some((Source::Atmosphere(seen.lit()), seen.illuminance())),
            None => data.sky.filter(|_| renders_view).and_then(|sky| {
                let (size, shown, sun) = self.passes.meshes.texture_shown(sky.texture)?;
                Some((
                    Source::Image {
                        sky,
                        size,
                        shown,
                        sun,
                    },
                    sky.luminance,
                ))
            }),
        };
        if atmosphere.is_none() && renders_view {
            releases.tables = true;
        }
        if sky.is_none() && renders_view {
            releases.sky_light = true;
        }
        let effects = self.effects(
            data,
            decided,
            sky.is_some(),
            most,
            rendered,
            drawing,
            had_uploads,
            releases,
        )?;
        Ok(Ready {
            jitter,
            view_projection,
            taa_fresh,
            dof_coc,
            dof_coc_fresh,
            atmosphere,
            sky,
            effects,
        })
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
            // The shadow maps' texels are placed from the origin, so they hold nothing of the new
            // one's.
            self.carried.shadows.cache.forget();
            self.passes.meshes.casters_forgotten();
            self.passes.meshes.moved(moved);
            if let Some(traced) = &mut self.passes.traced {
                traced.invalidated();
            }
            self.passes.particles.moved(moved);
            self.passes.taa.moved(moved);
            self.passes.depth_of_field.moved(moved);
            self.carried.ao.moved(moved);
            self.carried.ao_found.moved(moved);
            self.carried.near.history.moved(moved);
            self.carried.reflections.moved(moved);
            self.carried.fog.moved(moved);
            self.carried.bounce.moved(moved);
            if let Some(pass) = &mut self.passes.bounce_light {
                pass.moved(moved);
            }
            self.passes.motion_blur.moved(moved);
        }
        // TAA's history, depth of field's CoC history, skinning's previous-frame poses,
        // and reflections' kept colors are of the view before the cut. They're forgotten even if this
        // frame doesn't render, so the next frame doesn't reuse them either. Bounce light's probes
        // are the world's, and those that the view still stands among go on.
        if data.forgets_history() {
            self.passes.taa.forget();
            self.passes.depth_of_field.forget();
            self.passes.skinning.forget();
            self.passes.lighting.forget();
            self.carried.reflections.cut();
            let eye = data.viewpoint.position - data.origin;
            let ahead = (data.viewpoint.rotation * Vec3::NEG_Z).as_dvec3();
            match data.forgets_probes() {
                true => self.carried.bounce.cut(eye, ahead),
                false => self.carried.bounce.jumped(eye, ahead),
            }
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

    /// The pixels the view shows in place of its draws, if it has an area (`has_view`) and there
    /// are some to show.
    ///
    /// A resized texture is staged in `carried.pending_pixels` until `Frames::begin` succeeds so
    /// a skipped frame preserves the previously written pixels texture intact.
    fn pixels_of<'a>(
        &mut self,
        data: &RenderData<'a>,
        has_view: bool,
    ) -> Result<Option<Pixels<'a>>> {
        self.carried.pending_pixels = None;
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
            self.carried.pending_pixels = Some(texture);
        }
        let shown = pixels.filter(|Pixels { size, bytes, .. }| {
            if self
                .carried
                .pending_pixels
                .as_ref()
                .is_some_and(|texture| texture.size() == *size && bytes.is_some())
            {
                return true;
            }
            (self.pixels.as_ref()).is_some_and(|(texture, written)| {
                texture.size() == *size && (bytes.is_some() || *written)
            })
        });
        Ok(shown)
    }

    /// Updates view-mode warnings before path tracing plans.
    ///
    /// A view that shows paths traced, of a renderer that traces nothing, shows black, warned of
    /// once while frames ask.
    fn modes(&mut self, decided: &Decided<'_>) {
        if decided.image_shown.is_none() {
            self.missing = None;
        }
        let path_traced = decided.path_traced;
        if path_traced == Some(false) {
            if !self.untraced_warned {
                warn!(
                    code = codes::RENDERER_NO_TRACING.as_str(),
                    "the view shows paths traced, but the renderer traces nothing, as a shipped \
                     game's does: it shows black"
                );
                self.untraced_warned = true;
            }
        } else {
            self.untraced_warned = false;
        }
    }

    /// The view's bounce light, ambient occlusion and reflections, staging resized images and
    /// deferring releases into `releases` until `Frames::begin` succeeds. Ambient occlusion needs a
    /// sky (`skied`) or bounce light, and reflections those or any light.
    #[expect(
        clippy::too_many_arguments,
        reason = "prepares effects transactionally from per-frame view inputs"
    )]
    fn effects(
        &mut self,
        data: &RenderData<'_>,
        decided: &Decided<'_>,
        skied: bool,
        most: [u32; 2],
        rendered: [u32; 2],
        number: u64,
        had_uploads: bool,
        releases: &mut DeferredReleases,
    ) -> Result<Effects> {
        let renders_view = decided.shows == Shows::View;
        if data.bounce_light.is_some_and(|light| light.lights())
            && !self.bounces
            && !self.unbounced_warned
        {
            warn!(
                code = codes::RENDERER_NO_BOUNCE_LIGHT.as_str(),
                "the frame asks for bounce light, but the renderer doesn't keep what its rays \
                 trace: it takes none"
            );
            self.unbounced_warned = true;
        }
        if decided.path_traced.is_some() {
            releases.ao = true;
            releases.near = true;
            releases.reflections = true;
            releases.fog = true;
            releases.bounce = true;
            releases.bounce_inactive = true;
            releases.taa_forget = true;
            releases.dof_coc_forget = true;
            return Ok(Effects {
                occluded: None,
                occlusion_size: [0, 0],
                occluded_against: None,
                near: None,
                reflected: None,
                traced: None,
                rt_reflections: false,
                volumed: false,
                bounce_retained: false,
                bounced: None,
            });
        }
        let perspective = matches!(data.viewpoint.projection, Projection::Perspective { .. });
        let might_light = skied
            || !data.lights.is_empty()
            || self
                .passes
                .traced
                .as_ref()
                .is_some_and(|traced| traced.emitter_count() > 0)
            || had_uploads
            || !data.uploads.is_empty()
            || !self.passes.meshes.streaming().is_empty()
            || self.passes.meshes.traced_scene_emitters() > 0
            || self.passes.meshes.traced_frame_emitters(data.draws) > 0;
        let bounce_retained = decided.bounce_retained && self.bounces && might_light;
        let bounced = (decided.bounce_active && self.bounces && might_light)
            .then_some(data.bounce_light)
            .flatten();
        if bounced.is_some() {
            self.carried.bounce.prepare(&self.device)?;
            if self.passes.bounce_light.is_none() {
                self.passes.bounce_light = Some(BounceLightPass::new(&self.device));
            }
            if self.passes.traced.is_none() {
                self.passes.traced = Some(TracedScene::new(&self.device)?);
            }
        } else if renders_view && !bounce_retained {
            releases.bounce = true;
            releases.bounce_inactive = true;
        }
        // Ambient occlusion darkens only light from all around: a sky's, or bounce light's. It
        // needs a perspective, because it reads the perspective's depth.
        // Where bounce light's rays run, a ray a pixel gathers the light in the occlusion's place.
        let gathers = self.gathers_light && bounced.is_some() && perspective;
        let gather_size = near::gather_size(rendered, data.viewport.size);
        if gathers {
            // Images of another size start it over, so they're staged before its history is asked for.
            (self.carried.near.history).prepare(&self.device, gather_size)?;
        } else if renders_view {
            releases.near = true;
        }
        let near = gathers.then(|| {
            let kept = &mut self.carried.near;
            let against = (kept.history).against(number, data.forgets_history());
            near::Gathers {
                size: gather_size,
                against,
                most: kept.most(),
                relit: (self.passes.bounce_light.as_ref()).is_some_and(BounceLightPass::relights),
                gathered: kept.gathered(against.is_none()),
                exposure: kept.exposure,
            }
        });
        let occluded = (data.ambient_occlusion)
            .filter(|_| near.is_none())
            .filter(|occlusion| occlusion.darkens() && (skied || bounce_retained) && perspective);
        // The occlusion is averaged over frames in a history of the occlusion's size at most. A frame
        // rendering the view without occlusion defers releasing the history. The average is against
        // what the frame before accumulated, if it did and this frame keeps history.
        let occlusion_size =
            |drawn| ao::occlusion_size(drawn, data.viewport.size, self.half_size_occlusion);
        if occluded.is_some() {
            (self.carried.ao).prepare(&self.device, occlusion_size(most))?;
        } else if renders_view {
            releases.ao = true;
        }
        let occlusion_size = occlusion_size(rendered);
        let occluded_against = (self.carried.ao).against(number, data.forgets_history());
        // Under a perspective, reflections trace through its depth against the colors the frame
        // before kept, wherever something lights the view: unlit, a surface reflects nothing. Each
        // reflecting frame keeps its colors for the next, in images of the most the view is drawn at.
        // A frame that shows a kept view leaves them be, for the view to go on from: it isn't
        // antialiased, so images made for it would hold no lobes.
        let lit = skied || bounce_retained || !data.lights.is_empty();
        let reflected = (data.reflections)
            .filter(|_| renders_view)
            .filter(|reflections| reflections.reflects() && lit && perspective);
        if reflected.is_some() {
            // Antialiasing's frames average each lobe's rays. A frame that shows a part of its
            // shading or an image instead, unantialiased, goes on as the frame before did.
            let lobes = match self.carried.reflections.spreads() {
                Some(spreads) if data.view_mode.is_some() => spreads,
                _ => data.antialiasing == Antialiasing::Taa,
            };
            let budget = (self.reflection_rays)
                .unwrap_or_else(|| reflections::ray_budget(self.device.ray_query()));
            self.carried
                .reflections
                .prepare(&self.device, most, lobes, budget)?;
        } else if renders_view {
            releases.reflections = true;
        }
        // Reflections trace against the colors the frame before kept, if it kept them and this frame
        // keeps its history. They also take how that frame drew the colors. Rays through the scene
        // need none, as in the frame after a cut or at another most size.
        let kept = (self.carried.reflections).traced_against(number, data.forgets_history());
        // Where the picture is dark, they wait for what they'd find: their mean is forgotten while
        // probes start over, and in Bistro they take over half of a frame that nobody sees.
        let unlit = self.view_hidden
            && (self.bounce_settling || had_uploads || !self.passes.meshes.streaming().is_empty());
        let rays_shown = matches!(
            data.view_mode,
            Some(ViewMode::Shading(Channel::ReflectionRays))
        );
        let scene = self.passes.traced.is_some() && !rays_shown;
        let traced = reflected
            .filter(|_| !unlit)
            .filter(|reflections| kept.is_some() || (reflections.ray_traced && scene))
            .map(|reflections| (reflections, kept));
        if traced.is_some_and(|(s, _)| s.ray_traced)
            && self.passes.traced.is_none()
            && !self.warned_no_rt
        {
            warn!(
                code = codes::RENDERER_NO_RT_REFLECTIONS.as_str(),
                "the frame asks for ray-traced reflections, but the renderer doesn't keep what \
                 its rays trace: falling back to screen-space reflections"
            );
            self.warned_no_rt = true;
        }
        let rt_reflections = traced.is_some_and(|(s, _)| s.ray_traced) && scene;
        // Within its reach, fog under a perspective is lit in a volume of froxels, in images kept
        // at the froxels' size.
        let volumed = renders_view && fog::volumed(data.fog, perspective);
        if volumed {
            self.carried.fog.prepare(&self.device, most)?;
        } else if renders_view {
            releases.fog = true;
        }
        Ok(Effects {
            occluded,
            occlusion_size,
            occluded_against,
            near,
            reflected,
            traced,
            rt_reflections,
            volumed,
            bounce_retained,
            bounced,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Draws, Shaders};

    #[test]
    fn arena_totals_accounts_for_draws_slots_pixels_and_largest_upload() {
        let mut shaders = Shaders::default();
        let mut draws = Draws::default();
        draws.extend_kept_sprites(&mut shaders, 0..1000);
        let (draws_total, draws_largest) = mesh::draws_bytes(&draws);
        let expected_slots = (1000 * size_of::<u32>() as u64).next_multiple_of(16);
        assert_eq!(draws_total, expected_slots);
        assert_eq!(draws_largest, expected_slots);

        let pixel_buf = vec![0u8; 64 * 64 * 4];
        let pixels = Pixels {
            size: [64, 64],
            bytes: Some(&pixel_buf),
            at: [0, 0],
            shown: [64, 64],
        };
        let (px_total, px_largest) = pixels_upload_bytes(Some(pixels));
        assert_eq!(px_total, 64 * 64 * 4);
        assert_eq!(px_largest, 64 * 64 * 4);
        assert_eq!(pixels_upload_bytes(None), (0, 0));

        let mut totals = ArenaTotals::new();
        totals.add_pair((draws_total, draws_largest));
        totals.add_pair((px_total, px_largest));
        totals.add_one(128);
        let (total, largest) = totals.finish();
        assert_eq!(total, ARENA_OVERHEAD + draws_total + px_total + 128);
        assert_eq!(largest, px_largest.max(draws_largest));
    }

    #[cfg(feature = "egui")]
    #[test]
    fn ui_frame_upload_bytes_counts_vertices_and_indices() {
        let mut mesh = epaint::Mesh::with_texture(epaint::TextureId::default());
        mesh.vertices.resize(
            4,
            epaint::Vertex {
                pos: epaint::Pos2::ZERO,
                uv: epaint::Pos2::ZERO,
                color: epaint::Color32::WHITE,
            },
        );
        mesh.indices.extend_from_slice(&[0, 1, 2, 2, 3, 0]);
        let primitives = [epaint::ClippedPrimitive {
            clip_rect: epaint::Rect::EVERYTHING,
            primitive: epaint::Primitive::Mesh(mesh),
        }];
        let mut delta = epaint::textures::TexturesDelta::default();
        let frame = EguiFrame {
            primitives: &primitives,
            textures: &mut delta,
            pixels_per_point: 1.0,
        };
        let verts = (4 * size_of::<epaint::Vertex>() as u64).next_multiple_of(16);
        let inds = (6 * size_of::<u32>() as u64).next_multiple_of(16);
        let (total, largest) = UiPass::frame_upload_bytes(&frame);
        assert_eq!(total, verts + inds);
        assert_eq!(largest, verts.max(inds));
    }
}
