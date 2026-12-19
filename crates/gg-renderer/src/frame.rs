//! A frame: which passes it runs, planned into its render graph, and their recording.

use std::time::Duration;

use gg_core::math::{Mat4, Vec2, Vec3, Vec4, libm};
use gg_core::{Error, Result};
use gg_gpu::{
    ColorImage, Format, Frame, Frames, ImageId, PassId, Target, Texture as GpuTexture,
    TextureFormat,
};
use tracing::warn;

use crate::BounceLight;
use crate::atmosphere::AtmospherePass;
use crate::bounce_light::{self, BounceLightPass};
use crate::cluster::{ClusterPlan, Lighting};
use crate::display::OutputLight;
use crate::egui_frame::EguiFrame;
use crate::exposure::Adapting;
use crate::mesh::{CullPlan, LodView, MeshPass};
use crate::particles::{ParticlePass, ParticlePlan};
use crate::passes::Passes;
use crate::pick::Picks;
use crate::shadow::{self, CASCADES, Cascades, Piece, Step, Tiles};
use crate::skin::{SkinPlan, Skinning};
use crate::sky::{SkyLit, SkyPass, Source};
use crate::smaa::SmaaPass;
use crate::tonemap::{self, Look};
use crate::trace::{self, TracePass};
use crate::traced::{TracedPlan, TracedScene};
use crate::upscale;
use crate::view::{OutlinePlan, View};
use crate::view_mode::ViewModePass;
use crate::{
    AmbientOcclusion, Antialiasing, Channel, ColorGrading, DrawCounts, Fog, Hdr, ImagePlacement,
    OFFSCREEN, Output, Pixels, Projection, Reflections, RenderData, RenderLight, RenderLightKind,
    Renderer, ViewMode, Viewpoint, Viewport, ao, atmosphere, behind, bloom, codes, depth_of_field,
    exposure, fog, lens, mesh, motion_blur, reflections, sky, smaa, taa, view_blur, view_mode,
};

mod carried;
mod decide;
mod plan;
mod record;

pub(crate) use carried::Carried;
use carried::{Bound, Planned};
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

/// The most bytes a frame takes of its arena for what the world can grow, and 1 MiB for the rest.
///
/// That is the scene's changes and the texture writes. When raster passes run or the frame shows a
/// kept view, it adds the draws' and canvas's arrays, culling runs and particles (for full raster).
/// When the frame renders a view, it includes lights, skins' joints if skinned, and trace tables.
fn arena_bytes(
    data: &RenderData<'_>,
    view: &ViewPlan<'_>,
    meshes: &MeshPass,
    lighting: &Lighting,
    particles: &ParticlePass,
    skinning: &Skinning,
    traced: Option<&TracedScene>,
) -> u64 {
    let aligned = |bytes: usize| (bytes as u64).next_multiple_of(16);
    let draws_bytes = || {
        let mut bytes = 0;
        for draws in [data.draws, data.canvas] {
            bytes += aligned(size_of_val(draws.transforms.as_slice()))
                + aligned(size_of_val(draws.ids.as_slice()))
                + aligned(draws.params.len());
        }
        bytes
    };
    let mut bytes = meshes.upload_bytes(data.uploads) + (1 << 20);
    match view {
        ViewPlan::Kept(_) => {
            bytes += draws_bytes()
                + aligned(size_of_val(data.draws.joints.as_slice()))
                + aligned(size_of_val(lighting.lights()))
                + particles.upload_bytes();
        }
        ViewPlan::View(view) => {
            bytes += aligned(size_of_val(lighting.lights()));
            if view.skin.is_some() {
                bytes += aligned(size_of_val(data.draws.joints.as_slice()))
                    + aligned(skinning.prev_joints_bytes());
            }
            let mut has_traced = false;
            match &view.raster {
                ViewRaster::None => {}
                ViewRaster::IdsOnly(ids) => {
                    bytes += draws_bytes();
                    bytes += ids.cull.as_ref().map_or(0, CullPlan::upload_bytes);
                }
                ViewRaster::Full(full) => {
                    bytes += draws_bytes() + particles.upload_bytes();
                    bytes += full.before.cull.as_ref().map_or(0, CullPlan::upload_bytes);
                    has_traced = full.before.traced.is_some();
                    if full.before.bounce.is_some() {
                        bytes += BounceLightPass::upload_bytes();
                    }
                    if full
                        .drawn
                        .opaque
                        .early()
                        .and_then(|early| early.reflections.as_ref())
                        .is_some_and(reflections::Plan::has_rt)
                    {
                        bytes += reflections::ReflectionPass::rt_upload_bytes();
                    }
                    if full.post.coc.is_some() {
                        bytes += aligned(depth_of_field::DepthOfFieldPass::coc_upload_bytes());
                    }
                }
            }
            if (view.finish.trace.is_some() || has_traced)
                && let Some(traced) = traced
            {
                bytes += traced.upload_bytes(meshes, data.draws);
            }
        }
        ViewPlan::Nothing | ViewPlan::Pixels(_) => {}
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
    /// Minimal passes at the view's own size to populate IDs for picks or an outline while paths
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

/// What a frame planned for the game's view, as [`Decided::shows`] says.
#[expect(
    clippy::large_enum_variant,
    reason = "made on the stack each frame: boxing the view's passes would allocate"
)]
enum ViewPlan<'a> {
    Nothing,
    Pixels(Pixels<'a>),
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
    depth: ImageId,
    opaque: Opaque,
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
            colors: self.shown,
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
    back: Option<(PassId, ImageId)>,
    ao: Option<ao::Plan>,
    reflections: Option<reflections::Plan>,
}

impl EarlyPasses {
    /// What the view's shading passes sample: the ambient occlusion and reflections the view has.
    fn sampled(&self) -> [Option<ImageId>; 4] {
        let reflected = (self.reflections.as_ref()).map(reflections::Plan::sampled);
        let [colors, surfaces, planes] = [0, 1, 2].map(|i| reflected.map(|images| images[i]));
        [
            self.ao.as_ref().map(ao::Plan::image),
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
    /// The map of each cascade that the view reads: its still map, or its moving map where
    /// something moves over it. They're the frame's targets.
    maps: [ImageId; CASCADES],
    draws: [ShadowDraw; CASCADES],
    moving: [Option<MovingDraw>; CASCADES],
    /// Each cascade's pass drawing what glass lets through, after its shadow map, and the map it
    /// draws, where glass casts ([`crate::shadow`]).
    passing: Option<[(PassId, ImageId); CASCADES]>,
}

/// What a frame draws of a cascade's still map, as its [`Redraw`](shadow::Redraw) says.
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

/// What a frame does with a cascade's moving map, as its [`Moving`](shadow::Moving) says.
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
    steps: [Step; CASCADES],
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
    /// What the view's draws render at: `view_size` by the render scale.
    size: [u32; 2],
    /// The view's own size, which the canvas, outline and picks take.
    view_size: [u32; 2],
    /// What the passes after antialiasing run at: `view_size` where TAA resolves, which upscales,
    /// else `size`. Depth, motion and IDs stay at `size`.
    post_size: [u32; 2],
    /// Whether the colors are upscaled from `post_size` before the canvas: `size` is below
    /// `view_size` and TAA doesn't resolve.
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
    shining: &'a [RenderLight],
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
    /// Cascade 0 probe spacing retained for AO radius capping on non-bounce shading channels.
    bounce_ao_spacing: Option<f32>,
    visibility_buffer: bool,
    /// Whether the view draws glass, before which its pass splits to copy what's behind it
    /// ([`crate::behind`]): what glass reflects, and what glass that bends light lets through.
    /// Only where it shows its light.
    glassy: bool,
    /// Whether the view draws glass that bends light, whose solids' back faces draw before it.
    bends: bool,
    /// Whether what blends splits at the view's glass: where it draws glass, and blends after the
    /// scene's place by shaders that split ([`Part::BehindGlass`](crate::mesh::Part::BehindGlass)).
    /// What blends then draws apart from what's opaque, after the depth of the nearest glass.
    splits: bool,
    occluded: Option<AmbientOcclusion>,
    occluded_against: Option<Mat4>,
    occlusion_size: [u32; 2],
    reflected: Option<Reflections>,
    traced: Option<(Reflections, reflections::Kept)>,
    /// Whether SSR misses fall back to ray-traced reflections through `Before::traced`.
    rt_reflections: bool,
    /// TAA's first target ([`carried::Firsts::taa`]).
    resolved: usize,
    /// Whether thin-lens depth of field temporally resolves circles of confusion this frame.
    dof_coc: bool,
    /// [`carried::Firsts::dof_coc`].
    dof_coc_first: usize,
    /// [`carried::Firsts::reflections`].
    reflections_first: usize,
    /// [`carried::Firsts::ao`].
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

/// What recording the game's view writes besides the frame: the passes, the picks, and the number
/// of the last frame that read the view back.
///
/// They're borrowed apart from the renderer's frames, graph and targets, because the frame being
/// recorded holds those.
struct Recorder<'a> {
    passes: &'a mut Passes,
    view_read: &'a mut u64,
    /// The number of the last frame that read the view's light back.
    light_read: &'a mut u64,
    picks: &'a mut Picks,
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

/// Ambient occlusion and reflections, as a frame takes them: see [`Viewing`]'s fields of the same
/// names.
struct Effects {
    occluded: Option<AmbientOcclusion>,
    occlusion_size: [u32; 2],
    occluded_against: Option<Mat4>,
    reflected: Option<Reflections>,
    traced: Option<(Reflections, reflections::Kept)>,
    /// Whether SSR misses fall back to ray-traced reflections this frame.
    rt_reflections: bool,
    /// Whether the view fogs through a volume ([`fog::volumed`]).
    volumed: bool,
    /// Whether the view retains bounce light probe atlases and AO capping (including on non-bounce
    /// shading channels).
    bounce_retained: bool,
    /// Cascade 0 spacing retained for AO radius capping when `bounce_retained` is true.
    bounce_ao_spacing: Option<f32>,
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
    /// Whether thin-lens depth of field temporally resolves circles of confusion this frame.
    dof_coc: bool,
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
    atmosphere: &AtmospherePass,
    sky: &SkyPass,
) -> Result<Option<u64>> {
    let air = match tables {
        Some(tables) => Some(atmosphere.record(frame, tables)?),
        None => None,
    };
    if let Some(plan) = plan {
        match (tables, air) {
            (Some(tables), Some(air)) => atmosphere.cube(frame, plan, tables, air),
            _ => sky.image_to_cube(frame, plan)?,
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
        // uploads bring something, or an asset is still on its way to the GPU.
        let casters_unsteady =
            data.uploads.changes_casters() || !self.passes.meshes.streaming().is_empty();
        // This runs before the frame begins, because a failure after would present it unrendered.
        let changed = self.passes.meshes.add_shaders(data.uploads, number)?
            || !data.uploads.is_empty()
            || !self.passes.meshes.streaming().is_empty();
        // A blurred view isn't kept while bounce light settles.
        let settled = self
            .kept_view
            .settled(&data, changed || self.bounce_settling);
        self.capped.warn(data.draws, data.canvas);
        // Every frame, rendered or not, so a viewpoint that can't project always panics. A view
        // without an area draws nothing, so its aspect ratio doesn't matter.
        let [width, height] = data.viewport.size;
        let unjittered = data.viewpoint.view_projection(data.viewport.aspect());
        let has_view = width > 0 && height > 0;
        let pixels_shown = self.pixels_of(&data, has_view)?;
        // What the view renders at before it's upscaled to its own size. A view drawn below its
        // size under TAA is upscaled by the resolve; otherwise by the upscale pass, which the kept
        // view's frame drew last. The data's antialiasing decides that, because a frame showing
        // the kept view decides none.
        let rendered = upscale::rendered(data.viewport.size, data.render_scale);
        let spatial = rendered != data.viewport.size && data.antialiasing != Antialiasing::Taa;
        let light = self.output_light(data.display.hdr)?;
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
        let decided = decide(&data, facts);
        let path_traced = decided.path_traced.is_some();
        // Path tracing skips upscaling; IDs-only raster renders directly at the view's size.
        let rendered = if path_traced {
            data.viewport.size
        } else {
            rendered
        };
        let renders_view = decided.shows == Shows::View;
        let shows_kept = decided.shows == Shows::Kept;
        let antialiased = decided.antialiasing == Antialiasing::Taa;
        let Ready {
            jitter,
            view_projection,
            dof_coc,
            atmosphere,
            sky,
            effects,
        } = self.ready(&data, &decided, &altitude, unjittered, rendered, drawing)?;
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
            self.passes.lighting.order(shining, caster, &data.viewpoint);
            if path_traced {
                self.passes.particles.forget();
            }
        } else if !shows_kept {
            // The pool goes undeclared, so the graph lets go of it, unless the graph holds it.
            self.passes.particles.forget();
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
            Cascades::fit(caster, &data.viewpoint, aspect, data.shadow_quality)
        });
        let shadow_lod = LodView::new(&unjittered, rendered);
        let shadowed = match cascades {
            Some(mut cascades) => {
                if (self.carried.shadows).prepare(&self.device, cascades.map_size())? {
                    self.passes.meshes.casters_forgotten();
                }
                let moved = (self.passes.meshes.casters_moved(data.draws, shadow_lod))
                    .filter(|_| !casters_unsteady);
                let steps = self.carried.shadows.cache.plan(&mut cascades, moved);
                // The moving maps are made once something moves over a still map.
                if steps.iter().any(|step| step.moving.is_some()) {
                    self.carried.shadows.prepare_moving(&self.device)?;
                }
                Some((cascades, steps))
            }
            None => {
                if renders_view {
                    self.carried.shadows.release();
                    self.passes.meshes.casters_forgotten();
                }
                None
            }
        };
        // The UI's pipelines wait for a UI to draw, because most runs of a game draw none.
        if let Some(ui) = ui {
            self.passes.ui.prepare(self.output.format(), ui)?;
        }
        for (key, swapchain) in self.window_keys.iter().zip(&self.windows) {
            if let Some((_, window)) = windows.iter().find(|(drawn, _)| drawn == key) {
                self.passes.ui.prepare(swapchain.format(), window)?;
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
        // The images frames carry, as the targets after the windows'.
        let bound = Bound {
            windows: windows_drawn,
            taa: if !path_traced && antialiased {
                self.carried.taa.target_count()
            } else {
                0
            },
            dof_coc: !path_traced && dof_coc,
            reflections: !path_traced && effects.reflected.is_some(),
            ao: !path_traced && effects.occluded.is_some(),
            tables: atmosphere.is_some(),
            sky_light: self.carried.prefilters(sky),
            fog: !path_traced && effects.volumed,
            bounce: !path_traced && effects.bounced.is_some(),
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
        } = self.carried.plan(&self.device, graph, bound, air, sky)?;
        let full_raster = renders_view && !path_traced;
        let partial_before = self
            .passes
            .traced
            .as_ref()
            .is_some_and(TracedScene::is_partial);
        let streaming_empty_before =
            !data.uploads.uploads_assets() && self.passes.meshes.streaming().is_empty();
        let bounce_input = effects.bounced.map(|light| {
            let pass = (self.passes.bounce_light.as_ref()).expect("made as the frame decided it");
            // Only perspective frames take bounce light.
            let width = match data.viewpoint.projection {
                Projection::Perspective { fov, .. } => {
                    2.0 * f64::from(libm::tanf(fov / 2.0)) * f64::from(data.viewport.aspect())
                }
                Projection::Orthographic { .. } => 0.0,
            };
            let seen = bounce_light::Seen {
                number,
                origin: data.origin,
                eye: data.viewpoint.position,
                width,
                cut: data.forgets_history(),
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
        let viewing = Viewing {
            size: rendered,
            view_size: size,
            post_size: if antialiased { size } else { rendered },
            upscaled: decided.upscaled,
            ids_read: decided.ids_read,
            picks_read: decided.picks_read,
            number: drawing,
            unjittered,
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
            shining,
            image_sun: image_sun.is_some(),
            sky,
            tables: &tables,
            plan: &plan,
            held,
            fogged: full_raster && data.fog.is_some_and(|fog| fog.shows()),
            fog_volume: effects.volumed.then(|| {
                let reach = data.fog.map_or(0.0, |fog| fog.volume);
                // Only what casts shadows covers the fog.
                let cover = (self.passes.meshes.casts(data.draws))
                    .then(|| fog::Cover::fit(data.viewpoint.position, data.origin, reach));
                let forgets = data.forgets_history();
                (self.carried.fog).volumed(firsts.fog, drawing, rendered, reach, forgets, cover)
            }),
            fog_first: firsts.fog,
            bounce: bounce_input,
            bounce_ao_spacing: effects.bounce_ao_spacing,
            visibility_buffer: self.visibility_buffer,
            glassy,
            bends: full_raster
                && !view_mode::shading(data.view_mode)
                && self.passes.meshes.bends(data.draws),
            splits: glassy && self.passes.meshes.splits(data.draws),
            occluded: effects.occluded,
            occluded_against: effects.occluded_against,
            occlusion_size: effects.occlusion_size,
            reflected: effects.reflected,
            traced: effects.traced,
            rt_reflections: effects.rt_reflections,
            resolved: firsts.taa,
            dof_coc,
            dof_coc_first: firsts.dof_coc,
            reflections_first: firsts.reflections,
            occlusion_first: firsts.ao,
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
        let planned = match decided.shows {
            Shows::View => {
                let planner = plan::Planner {
                    graph,
                    passes: &mut self.passes,
                    missing: &mut self.missing,
                    images: &mut self.images,
                };
                let view = planner.plan_view(&data, &viewing, shadowed.as_ref());
                // The kept maps and bounce light's probe atlases are targets, which the graph
                // doesn't list.
                if let (true, Some(shadowed)) = (data.list_images, &shadowed) {
                    self.images
                        .extend(shadow::NAMES.map(|name| crate::FrameImage {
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
                &data,
                &viewing,
                spatial,
            )),
            Shows::Pixels => {
                ViewPlan::Pixels(pixels_shown.expect("the frame shows pixels only if they show"))
            }
            Shows::Nothing => ViewPlan::Nothing,
        };
        let finish = match &planned {
            ViewPlan::View(view) => Some(&view.finish),
            ViewPlan::Kept(kept) => Some(&kept.finish),
            ViewPlan::Pixels(_) | ViewPlan::Nothing => None,
        };
        let clear = light.cleared(data.clear_color);
        let window_passes = &mut self.window_passes;
        let frame_pass =
            plan::plan_frame(graph, output, clear, finish, windows_drawn, window_passes);
        // Room for what the world can grow is found before anything is acquired. So a frame that
        // GPU memory has no room for is skipped whole, rather than failing midway.
        if let Err(error) = self.passes.meshes.grow_scene() {
            let particles = full_raster.then_some(&mut self.passes.particles);
            let (skips, most) = (&mut self.skips, self.most_skipped);
            return skipped(&mut self.frames, skips, most, particles, number, error);
        }
        let (meshes, lighting, particles, skinning, traced) = (
            &self.passes.meshes,
            &self.passes.lighting,
            &self.passes.particles,
            &self.passes.skinning,
            self.passes.traced.as_ref(),
        );
        let bytes = arena_bytes(
            &data, &planned, meshes, lighting, particles, skinning, traced,
        );
        self.frames.reserve(bytes);
        let target = match &mut self.output {
            Output::Window(swapchain) => Target::Swapchain(swapchain),
            Output::Offscreen(image, ..) => Target::Image(image),
        };
        let others = (self.window_keys.iter().zip(&mut self.windows))
            .filter(|(key, _)| has_ui(key))
            .map(|(_, swapchain)| Target::Swapchain(swapchain));
        // The noise the occlusion uses, from the history. It's read before the frame takes the
        // history's images.
        let occlusion_noise = self.carried.ao.noise(unjittered);
        let targets = self.carried.targets(bound, target, others);
        let mut frame = {
            // Taken apart whole, so a frame that failed to begin borrows the frames no more.
            let begun = self.frames.begin(targets, &self.graph);
            let (begun, failed) =
                begun.map_or_else(|error| (None, Some(error)), |begun| (begun, None));
            if let Some(error) = failed {
                drop(begun);
                let particles = full_raster.then_some(&mut self.passes.particles);
                let (skips, most) = (&mut self.skips, self.most_skipped);
                return skipped(&mut self.frames, skips, most, particles, number, error);
            }
            let Some(frame) = begun else {
                // The births the frame planned aren't written. One that shows a kept view planned
                // none, and the graph still holds the pool.
                if full_raster {
                    self.passes.particles.forget();
                }
                return Ok(false);
            };
            frame
        };
        self.skips = 0;
        let (picks, adapting) = (&mut self.picks, &mut self.adapting);
        read_back(&frame, picks, &self.counted, &mut self.drawn, adapting);
        let bounce_readbacks = bounce_light::Readbacks::from_frame(&frame);
        // Reports the image sky's sun that frame found. That sun lights from the next frame on.
        if let (Some(sun), Some((_, luminance))) = (self.sky_sun.read(&frame), sky) {
            sky::report(sun, luminance, data.lights);
        }
        // What lit shading multiplies light by in this frame, as its view's exposure adapts.
        let adapting = &mut self.adapting[usize::from(data.from_viewport)];
        let exposure = adapting.step(data.auto_exposure, data.exposure, number, data.time);
        self.exposed = exposure;
        debug_assert_eq!(number, frame.number(), "the frame begun is the one planned");
        self.passes.meshes.upload(&mut frame, data.uploads)?;
        let traces_paths = decided.path_traced == Some(true) && decided.samples.is_some();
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
        let has_bounce_plan = planned_bounce_state.is_some();
        let skin_buffer = match &planned {
            ViewPlan::View(view) => view.skin.as_ref().map(SkinPlan::buffer),
            ViewPlan::Kept(_) | ViewPlan::Pixels(_) | ViewPlan::Nothing => None,
        };
        // What rays trace, gathered once for paths and before-view tracing passes alike.
        let gathered = match &mut self.passes.traced {
            Some(traced) if traces_paths || has_before_traced => {
                let uploaded = self.passes.meshes.uploaded();
                Some(traced.gather(
                    &mut frame,
                    &mut self.passes.meshes,
                    &self.passes.skinning,
                    skin_buffer,
                    data.draws,
                    uploaded,
                )?)
            }
            _ => None,
        };
        if let (Some(samples), true, Some(trace), Some(traced), Some(gathered)) = (
            decided.samples,
            traces_paths,
            &mut self.passes.trace,
            &mut self.passes.traced,
            gathered,
        ) {
            // An image sky's sun lights paths from the sky's image, not as a light. `shining` puts
            // it first among the lights, and their order keeps it first.
            let lights = self.passes.lighting.lights();
            let lights = &lights[usize::from(image_sun.is_some()).min(lights.len())..];
            let seen = trace::Seen {
                number,
                size,
                clip_from_world: unjittered,
                lights: bytemuck::cast_slice(lights),
                sky: sky.map(|(_, luminance)| luminance),
                prefiltered: plan.is_some(),
                turn: sky.map_or(0.0, |(source, _)| source.turn()),
                exposure,
                uploaded: self.passes.meshes.uploaded(),
                samples,
                bounces: decided.bounces,
                glass_as_cycles: self.glass_as_cycles,
                gpu_time: frame.gpu_time(),
            };
            trace.prepare(gathered, traced, &seen);
        } else if let (true, Some(traced), Some(gathered)) =
            (has_bounce_plan, &mut self.passes.traced, gathered)
        {
            let uploaded = self.passes.meshes.uploaded();
            traced.prepare_emitters(number, gathered, uploaded);
        }
        let has_emitters = self
            .passes
            .traced
            .as_ref()
            .is_some_and(|traced| traced.emitter_count() > 0);
        let bounce_lit = has_bounce_plan && (sky.is_some() || !shining.is_empty() || has_emitters);
        let partial_after = self
            .passes
            .traced
            .as_ref()
            .is_some_and(TracedScene::is_partial);
        let streaming_empty_after = self.passes.meshes.streaming().is_empty();
        self.passes.ui.write_textures(&mut frame)?;
        if let Some(smaa) = &mut self.passes.smaa {
            smaa.write_textures(&mut frame)?;
        }
        let air = record_sky(
            &mut frame,
            &tables,
            &plan,
            &self.passes.atmosphere,
            &self.passes.sky,
        )?;
        // Whether the frame keeps the view's colors for the next frame's reflections, and whether
        // it accumulates its ambient occlusion for the next frame. Both are noted once it's
        // submitted.
        let (keeps, accumulates) = match &planned {
            ViewPlan::View(view) => match &view.raster {
                ViewRaster::Full(full) => (
                    full.post.keep.is_some(),
                    (full.drawn.opaque.early()).is_some_and(|early| early.ao.is_some()),
                ),
                ViewRaster::None | ViewRaster::IdsOnly(_) => (false, false),
            },
            ViewPlan::Kept(_) | ViewPlan::Pixels(_) | ViewPlan::Nothing => (false, false),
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
                    data: &data,
                    viewing: &viewing,
                    exposure,
                    air,
                    occlusion_noise,
                    bounce_lit,
                };
                let (counts, culled) = recorder.record_view(&mut frame, view, &inputs, grading)?;
                (counts, Some((shown, size)), culled)
            }
            ViewPlan::Kept(kept) => {
                let grading = upload_grading(&mut frame, kept.finish.grades, &data.color_grading)?;
                let shown = kept.finish.shown_as(grading);
                let counts =
                    recorder.record_kept(&mut frame, kept, &data, &viewing, exposure, grading)?;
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
        if renders_view {
            self.kept_view.drew();
            self.passes.skinning.commit(drawing, data.draws);
        } else if shows_kept {
            self.kept_view.showed();
        }
        // The maps hold the shadows this frame drew or kept.
        if let Some(shadowed) = &shadowed {
            self.carried.shadows.commit(shadowed.steps);
            self.passes.meshes.casters_drawn(data.draws, shadow_lod);
        }
        if let Some(tables) = &tables {
            self.carried.tables.made(tables);
        }
        if let Some(plan) = &plan {
            self.carried.sky_light.prefiltered(plan);
            self.sky_sun.prefiltered(plan, number);
        }
        if keeps {
            let fog_sky = sky
                .filter(|_| plan.is_some() || held.is_some())
                .map(|(_, luminance)| luminance);
            let medium = reflections::KeptMedium {
                camera: data.viewpoint.position.as_vec3(),
                fog: data.fog,
                fog_sky,
                fog_sun: fog::sun_light(shining),
                fog_volumed: effects.volumed,
                aerial_luminance: atmosphere
                    .as_ref()
                    .filter(|_| tables.is_some())
                    .map_or(0.0, atmosphere::Seen::illuminance),
                irradiance: fog_sky.is_some(),
            };
            (self.carried.reflections).kept(drawing, rendered, unjittered, self.exposed, medium);
        } else if data.view_mode.is_some() && effects.traced.is_some() {
            self.carried.reflections.carry(drawing);
        }
        if accumulates {
            (self.carried.ao).accumulated(drawing, rendered, view_projection, unjittered);
        }
        if effects.volumed {
            let reach = data.fog.map_or(0.0, |fog| fog.volume);
            let eye = data.viewpoint.position.as_vec3();
            (self.carried.fog).lit(drawing, rendered, reach, unjittered, eye);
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
        self.waited = self.frames.waited();
        Ok(true)
    }

    /// The light the output shows, as the display's `hdr` asks. It sets the swapchain's HDR, or
    /// makes the offscreen image again at its size and color space.
    ///
    /// Where the OS says what the display shows now, highlights roll off to that.
    fn output_light(&mut self, hdr: Option<Hdr>) -> Result<OutputLight> {
        let peak = self.display_peak();
        let hdr = hdr.map(|hdr| hdr.with_peak(peak.unwrap_or(hdr.peak)));
        let display_peak = self.display_light().peak;
        match &mut self.output {
            // What the swapchain presents from here on is what the frame's pipelines are made for.
            Output::Window(swapchain) => swapchain.set_hdr(hdr.map(|hdr| hdr.light(display_peak))),
            Output::Offscreen(image, size, space) => {
                if image.size() != *size || image.color_space() != *space {
                    let [width, height] = *size;
                    let device = &self.device;
                    *image = ColorImage::in_color_space(device, width, height, *space, OFFSCREEN)?;
                }
            }
        }
        Ok(OutputLight::new(self.output.color_space(), hdr))
    }

    /// Makes what the frame needs before it plans its passes, as `decided` says.
    ///
    /// That is the passes made by the first frame that uses them, TAA's history and the frame's
    /// offset, the pipelines of the output's format, the atmosphere and sky the view shows, and its
    /// ambient occlusion and reflections. A frame rendering the view without some of these lets go
    /// of what they keep. `altitude` is the world's viewpoint, which only the atmosphere reads.
    fn ready(
        &mut self,
        data: &RenderData<'_>,
        decided: &Decided<'_>,
        altitude: &Viewpoint,
        unjittered: Mat4,
        rendered: [u32; 2],
        drawing: u64,
    ) -> Result<Ready> {
        let renders_view = decided.shows == Shows::View;
        // Antialiased temporally, the view except its canvas is drawn off by the frame's offset,
        // and culled as drawn. Antialiased by SMAA, the view is drawn as it is.
        let smaa = decided.antialiasing == Antialiasing::Smaa;
        if smaa && self.passes.smaa.is_none() {
            self.passes.smaa = Some(SmaaPass::new(&self.device)?);
        }
        self.modes(decided)?;
        // A frame rendering the view without antialiasing lets TAA's history go, as AO's and
        // reflections' below. History made again, or let go, holds none of the frame before. A
        // frame that doesn't begin leaves its number to the next, so TAA forgets that frame here.
        let (jitter, view_projection) = if decided.antialiasing == Antialiasing::Taa {
            if self
                .carried
                .taa
                .prepare(&self.device, rendered, data.viewport.size)?
            {
                self.passes.taa.forget();
            }
            let offsets = taa::offsets_for(rendered, data.viewport.size);
            let jitter = taa::normalized(self.passes.taa.offset(offsets), rendered);
            (jitter, taa::jitter(jitter) * unjittered)
        } else {
            if renders_view {
                self.carried.taa.release();
                self.passes.taa.forget();
            }
            (Vec2::ZERO, unjittered)
        };
        let dof_coc = decided.antialiasing == Antialiasing::Taa
            && data.depth_of_field.is_some_and(|focus| {
                depth_of_field::Circle::new(focus, &data.viewpoint, data.viewport.size)
                    .is_some_and(|circle| circle.uses_depth())
            });
        if dof_coc {
            if self
                .carried
                .dof_coc
                .prepare(&self.device, data.viewport.size)?
            {
                self.passes.depth_of_field.forget();
            }
        } else if renders_view {
            self.carried.dof_coc.release();
            self.passes.depth_of_field.forget();
        }
        let format = self.output.format();
        self.passes.tonemap.prepare(format)?;
        self.passes.view.prepare(format)?;
        if decided.hdr_kept {
            self.passes.tonemap.prepare(Format::HDR)?;
            self.passes.outline.prepare(Format::HDR)?;
        }
        let atmosphere = (data.atmosphere.filter(|_| renders_view))
            .map(|atmosphere| atmosphere::Seen::new(atmosphere, data.lights, altitude));
        // The source is the atmosphere, for a sun of illuminance 1, or the image sky while its slot
        // shows its own image. The image sky comes with that image's size and how many times the
        // slot has changed image.
        let sky = match &atmosphere {
            Some(seen) => Some((Source::Atmosphere(seen.lit()), seen.illuminance())),
            None => data.sky.filter(|_| renders_view).and_then(|sky| {
                let (size, shown) = self.passes.meshes.texture_shown(sky.texture)?;
                Some((Source::Image { sky, size, shown }, sky.luminance))
            }),
        };
        if atmosphere.is_none() && renders_view {
            self.carried.tables.forget();
        }
        let effects = self.effects(data, decided, sky.is_some(), rendered, drawing)?;
        Ok(Ready {
            jitter,
            view_projection,
            dof_coc,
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
            self.carried.reflections.moved(moved);
            self.carried.fog.moved(moved);
            self.carried.bounce.moved(moved);
            self.passes.motion_blur.moved(moved);
        }
        // TAA's history, depth of field's CoC history, skinning's previous-frame poses,
        // reflections' kept colors and bounce light's probe history are of the view before the
        // cut. They're forgotten even if this frame doesn't render, so the next frame doesn't
        // reuse them either.
        if data.forgets_history() {
            self.passes.taa.forget();
            self.passes.depth_of_field.forget();
            self.passes.skinning.forget();
            self.carried.reflections.cut();
            self.carried.bounce.cut();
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
    /// The pixels go into a texture of their size, remade as that size changes. Pixels to show
    /// again that no frame wrote at their size show nothing.
    fn pixels_of<'a>(
        &mut self,
        data: &RenderData<'a>,
        has_view: bool,
    ) -> Result<Option<Pixels<'a>>> {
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
        Ok(shown)
    }

    /// Makes the passes that show the view in place of its light, as `decided` says.
    ///
    /// A view that shows paths traced, of a renderer that traces nothing, shows black, warned of
    /// once while frames ask.
    fn modes(&mut self, decided: &Decided<'_>) -> Result<()> {
        if decided.image_shown.is_some() && self.passes.view_mode.is_none() {
            self.passes.view_mode = Some(ViewModePass::new(&self.device)?);
        }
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
            if self.passes.view_mode.is_none() {
                self.passes.view_mode = Some(ViewModePass::new(&self.device)?);
            }
        } else {
            self.untraced_warned = false;
        }
        if path_traced == Some(true)
            && let Some(traced) = &mut self.passes.traced
        {
            traced.ensure_emitter_pipelines()?;
            if self.passes.trace.is_none() {
                self.passes.trace = Some(TracePass::new(&self.device, traced.uses_queries())?);
            }
        }
        Ok(())
    }

    /// The view's bounce light, ambient occlusion and reflections, with the images they keep
    /// across frames made, or let go of by a frame rendering the view without them. Reflections
    /// and ambient occlusion each need a sky (`skied`) or bounce light.
    fn effects(
        &mut self,
        data: &RenderData<'_>,
        decided: &Decided<'_>,
        skied: bool,
        rendered: [u32; 2],
        number: u64,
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
            self.carried.ao.forget();
            self.carried.reflections.forget();
            self.carried.fog.forget();
            self.carried.bounce.forget();
            if let Some(pass) = &mut self.passes.bounce_light {
                pass.inactive();
            }
            self.bounce_settling = false;
            self.passes.taa.forget();
            self.passes.depth_of_field.forget();
            return Ok(Effects {
                occluded: None,
                occlusion_size: [0, 0],
                occluded_against: None,
                reflected: None,
                traced: None,
                rt_reflections: false,
                volumed: false,
                bounce_retained: false,
                bounce_ao_spacing: None,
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
                self.passes.bounce_light = Some(BounceLightPass::new(&self.device)?);
            }
            if self.passes.traced.is_none() {
                self.passes.traced = Some(TracedScene::new(&self.device)?);
            }
            if let Some(traced) = &mut self.passes.traced {
                traced.ensure_emitter_pipelines()?;
            }
        } else if renders_view && !bounce_retained {
            self.carried.bounce.forget();
            if let Some(pass) = &mut self.passes.bounce_light {
                pass.inactive();
            }
            self.bounce_settling = false;
        }
        let bounce_ao_spacing = bounce_retained
            .then(|| {
                self.carried
                    .bounce
                    .last_cascade0_spacing()
                    .or_else(|| data.bounce_light.map(|light| light.spacing))
            })
            .flatten();
        // Ambient occlusion darkens only light from all around: a sky's, or bounce light's. It
        // needs a perspective, because it reads the perspective's depth.
        let occluded = (data.ambient_occlusion)
            .filter(|occlusion| occlusion.darkens() && (skied || bounce_retained) && perspective);
        // The occlusion is averaged over frames in a history of the occlusion's size. A frame
        // rendering the view without occlusion lets the history go. The average is against what
        // the frame before accumulated, if it did at this size and this frame keeps its history.
        let occlusion_size = ao::occlusion_size(rendered, self.half_size_occlusion);
        if occluded.is_some() {
            self.carried.ao.prepare(&self.device, occlusion_size)?;
        } else if renders_view {
            self.carried.ao.forget();
        }
        let occluded_against = (self.carried.ao).against(number, rendered, data.forgets_history());
        // Under a perspective, reflections trace through its depth against the colors the frame
        // before kept, whenever a sky or bounce light supplies indirect specular. Each reflecting
        // frame keeps its colors for the next, in images of the view's size. A frame rendering the
        // view without reflections lets the images go.
        let reflected = (data.reflections).filter(|reflections| {
            reflections.reflects() && (skied || bounce_retained) && perspective
        });
        if reflected.is_some() {
            self.carried.reflections.prepare(&self.device, rendered)?;
        } else if renders_view {
            self.carried.reflections.forget();
        }
        // Reflections trace against the colors the frame before kept, if it kept them at this
        // size and this frame keeps its history. They also take how that frame drew the colors.
        let traced = reflected.zip(self.carried.reflections.traced_against(
            number,
            rendered,
            data.forgets_history(),
        ));
        let rays_shown = matches!(
            data.view_mode,
            Some(ViewMode::Shading(Channel::ReflectionRays))
        );
        if traced.is_some_and(|(s, _)| s.ray_traced)
            && self.passes.traced.is_none()
            && !self.passes.reflections.warned_no_rt
        {
            warn!(
                code = codes::RENDERER_NO_RT_REFLECTIONS.as_str(),
                "the frame asks for ray-traced reflections, but the renderer doesn't keep what \
                 its rays trace: falling back to screen-space reflections"
            );
            self.passes.reflections.warned_no_rt = true;
        }
        let rt_reflections = traced.is_some_and(|(s, _)| s.ray_traced)
            && self.passes.traced.is_some()
            && !rays_shown;
        if rt_reflections && let Some(traced_scene) = &self.passes.traced {
            self.passes
                .reflections
                .ensure_rt(&self.device, traced_scene.uses_queries())?;
        }
        // Within its reach, fog under a perspective is lit in a volume of froxels, in images kept
        // at the froxels' size. A frame rendering the view without it lets them go.
        let volumed = renders_view && fog::volumed(data.fog, perspective);
        if volumed {
            self.carried.fog.prepare(&self.device, rendered)?;
        } else if renders_view {
            self.carried.fog.forget();
        }
        Ok(Effects {
            occluded,
            occlusion_size,
            occluded_against,
            reflected,
            traced,
            rt_reflections,
            volumed,
            bounce_retained,
            bounce_ao_spacing,
            bounced,
        })
    }
}
