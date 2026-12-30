//! The renderer's passes: Tier 0 starts with only the output tonemap pipeline; all other passes
//! and per-format/per-variant pipelines build lazily on first use.

use std::sync::Arc;
use std::thread;

use gg_core::Result;
use gg_gpu::{Device, Format};

use crate::ao::AoPass;
use crate::atmosphere::AtmospherePass;
use crate::behind::BehindPass;
use crate::bloom::BloomPass;
use crate::bounce_light::BounceLightPass;
use crate::cluster::Lighting;
use crate::depth_of_field::DepthOfFieldPass;
use crate::egui_frame::UiPass;
use crate::exposure::ExposurePass;
use crate::fog::FogPass;
use crate::lens::LensPass;
use crate::mesh::{MeshPass, Outlined, Variant, VariantMask};
use crate::motion_blur::MotionBlurPass;
use crate::near::NearPass;
use crate::particles::ParticlePass;
use crate::reflections::ReflectionPass;
use crate::skin::Skinning;
use crate::sky::SkyPass;
use crate::smaa::SmaaPass;
use crate::taa::TaaPass;
use crate::tonemap::TonemapPass;
use crate::trace::TracePass;
use crate::traced::TracedScene;
use crate::upscale::UpscalePass;
use crate::view::{OutlinePass, ViewPass};
use crate::view_blur::ViewBlurPass;
use crate::view_mode::ViewModePass;
use crate::{Settings, parallel};

/// The renderer's passes: their pipelines, and what each keeps for itself between frames.
///
/// Recording borrows them whole, apart from the frames, graph and targets that the frame being
/// recorded holds.
pub(crate) struct Passes {
    pub(crate) meshes: MeshPass,
    pub(crate) view: ViewPass,
    pub(crate) bloom: Option<BloomPass>,
    pub(crate) tonemap: TonemapPass,
    pub(crate) outline: Option<OutlinePass>,
    pub(crate) fog: FogPass,
    pub(crate) taa: TaaPass,
    /// Made by the first frame that uses SMAA.
    pub(crate) smaa: Option<SmaaPass>,
    pub(crate) upscale: Option<UpscalePass>,
    /// Made by the first frame that shows an image.
    pub(crate) view_mode: Option<ViewModePass>,
    /// Made by the first frame that traces paths.
    pub(crate) trace: Option<TracePass>,
    /// Shared traced scene (acceleration structures and hit tables), made when tracing is enabled.
    pub(crate) traced: Option<TracedScene>,
    /// Made by the first frame that takes bounce light.
    pub(crate) bounce_light: Option<BounceLightPass>,
    pub(crate) sky: Option<SkyPass>,
    pub(crate) atmosphere: Option<AtmospherePass>,
    /// The frame's lights as shaders read them, and their binning into the view's clusters.
    pub(crate) lighting: Lighting,
    pub(crate) skinning: Skinning,
    /// Writes emitters' births before the frame draws, and draws the particles.
    pub(crate) particles: ParticlePass,
    pub(crate) ao: Option<AoPass>,
    pub(crate) near: Option<NearPass>,
    pub(crate) reflections: Option<ReflectionPass>,
    /// Copies the view behind glass that bends light.
    pub(crate) behind: Option<BehindPass>,
    /// Meters the view.
    pub(crate) exposure: Option<ExposurePass>,
    pub(crate) depth_of_field: DepthOfFieldPass,
    pub(crate) motion_blur: MotionBlurPass,
    pub(crate) lens: Option<LensPass>,
    pub(crate) view_blur: Option<ViewBlurPass>,
    pub(crate) ui: UiPass,
    /// The rectangles a frame copies into a kept shadow map, of what holds still or of what moves,
    /// kept so that copies allocate nothing once grown.
    pub(crate) shadow_copies: Vec<gg_gpu::CopyRegion>,
    /// What the frame draws of its lamps' shadows.
    pub(crate) lamp_work: crate::lamps::Work,
    /// The draws of what the frame outlines, alone. Empty where it outlines nothing.
    pub(crate) outlined: Outlined,
    /// Reusable scratch list of missing `(shader_index, Variant)` pairs built by
    /// `Renderer::prepare_pipelines`, cleared each frame so steady-state frames allocate nothing.
    pub(crate) missing_variants: Vec<(usize, Variant)>,
    /// Reusable per-shader wanted variant bitsets for `MeshPass::collect_needed_variants`,
    /// cleared each frame so steady-state frames allocate nothing.
    pub(crate) wanted_variants: Vec<VariantMask>,
}

impl Passes {
    /// Makes only Tier 0 passes for an output of `format` (`TonemapPass` for `format`, plus any
    /// shaders explicitly named in [`Settings::shaders`] and [`TracedScene`] when tracing is
    /// enabled). All other passes build lazily on the first frame that plans them.
    pub(crate) fn new(
        device: &Arc<Device>,
        format: Format,
        settings: &Settings<'_>,
    ) -> Result<Box<Self>> {
        let traces = settings.traces();
        // Without ray queries, the path tracer and bounce light build each mesh's hierarchy from
        // what the mesh pass keeps of it.
        let keeps_sources = traces && !device.ray_query();
        let (meshes, traced, tonemap) = if settings.shaders.is_empty() && !traces {
            (
                MeshPass::new(device, settings, keeps_sources)?,
                None,
                TonemapPass::new(device, format)?,
            )
        } else {
            thread::scope(|scope| {
                let meshes =
                    parallel::make(scope, || MeshPass::new(device, settings, keeps_sources));
                let traced = traces.then(|| parallel::make(scope, || TracedScene::new(device)));
                let tonemap = parallel::make(scope, || TonemapPass::new(device, format));
                Ok::<_, gg_core::Error>((
                    meshes.made()?,
                    traced.map(parallel::Making::made).transpose()?,
                    tonemap.made()?,
                ))
            })?
        };
        Ok(Box::new(Self {
            meshes,
            view: ViewPass::new(device),
            bloom: None,
            tonemap,
            outline: None,
            fog: FogPass::new(),
            taa: TaaPass::new(),
            smaa: None,
            upscale: None,
            view_mode: None,
            trace: None,
            traced,
            bounce_light: None,
            sky: None,
            atmosphere: None,
            lighting: Lighting::new(),
            skinning: Skinning::new(),
            particles: ParticlePass::new(),
            ao: None,
            near: None,
            reflections: None,
            behind: None,
            exposure: None,
            depth_of_field: DepthOfFieldPass::new(),
            motion_blur: MotionBlurPass::new(),
            lens: None,
            view_blur: None,
            ui: UiPass::new(device),
            shadow_copies: Vec::new(),
            lamp_work: crate::lamps::Work::default(),
            outlined: Outlined::default(),
            missing_variants: Vec::new(),
            wanted_variants: Vec::new(),
        }))
    }
}
