//! The renderer's passes, made together.

use std::sync::Arc;
use std::thread;

use gg_core::Result;
use gg_gpu::{ColorImage, Device, Format};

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
use crate::mesh::MeshPass;
use crate::motion_blur::MotionBlurPass;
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
    pub(crate) bloom: BloomPass,
    pub(crate) tonemap: TonemapPass,
    pub(crate) outline: OutlinePass,
    pub(crate) fog: FogPass,
    pub(crate) taa: TaaPass,
    /// Made by the first frame that uses SMAA.
    pub(crate) smaa: Option<SmaaPass>,
    pub(crate) upscale: UpscalePass,
    /// Made by the first frame that shows an image.
    pub(crate) view_mode: Option<ViewModePass>,
    /// Made by the first frame that traces paths.
    pub(crate) trace: Option<TracePass>,
    /// Shared traced scene (acceleration structures and hit tables), made when tracing is enabled.
    pub(crate) traced: Option<TracedScene>,
    /// Made by the first frame that takes bounce light.
    pub(crate) bounce_light: Option<BounceLightPass>,
    pub(crate) sky: SkyPass,
    pub(crate) atmosphere: AtmospherePass,
    /// The frame's lights as shaders read them, and their binning into the view's clusters.
    pub(crate) lighting: Lighting,
    pub(crate) skinning: Skinning,
    /// Writes emitters' births before the frame draws, and draws the particles.
    pub(crate) particles: ParticlePass,
    pub(crate) ao: AoPass,
    pub(crate) reflections: ReflectionPass,
    /// Copies the view behind glass that bends light.
    pub(crate) behind: BehindPass,
    /// Meters the view.
    pub(crate) exposure: ExposurePass,
    pub(crate) depth_of_field: DepthOfFieldPass,
    pub(crate) motion_blur: MotionBlurPass,
    pub(crate) lens: LensPass,
    pub(crate) view_blur: ViewBlurPass,
    pub(crate) ui: UiPass,
    /// The rectangles a frame copies into a kept shadow map, of what holds still or of what moves,
    /// kept so that copies allocate nothing once grown.
    pub(crate) shadow_copies: Vec<gg_gpu::CopyRegion>,
}

impl Passes {
    /// Makes the passes for an output of `format`.
    ///
    /// Each pass makes its pipelines on a thread of its own, because drivers compile shaders as
    /// pipelines are made. On macOS, that's seconds of a first start.
    ///
    /// - The upscale's, the sky's and the atmosphere's are made here, even for games that never
    ///   use them. Made by the first frame that needed them, each held a first start's first frame
    ///   about 0.1 s on an M5 Max. Here they're made beside view shading's, which takes 0.64 s.
    /// - SMAA's, the path tracer's, bounce light's and the view modes' wait for the first frame
    ///   that uses them.
    pub(crate) fn new(
        device: &Arc<Device>,
        format: Format,
        settings: &Settings<'_>,
    ) -> Result<Self> {
        let upload_budget = settings.upload_budget;
        let traces = settings.traces();
        // Without ray queries, the path tracer and bounce light build each mesh's hierarchy from
        // what the mesh pass keeps of it.
        let keeps_sources = traces && !device.ray_query();
        thread::scope(|scope| {
            let shaders = settings.shaders;
            let meshes = parallel::make(scope, || {
                MeshPass::new(device, upload_budget, shaders, keeps_sources)
            });
            let traced = traces.then(|| parallel::make(scope, || TracedScene::new(device)));
            let view = parallel::make(scope, || ViewPass::new(device, format));
            let bloom = parallel::make(scope, || BloomPass::new(device));
            let tonemap = parallel::make(scope, || TonemapPass::new(device, format));
            let outline = parallel::make(scope, || OutlinePass::new(device, ColorImage::FORMAT));
            let fog = parallel::make(scope, || FogPass::new(device));
            let taa = parallel::make(scope, || TaaPass::new(device));
            let lighting = parallel::make(scope, || Lighting::new(device));
            let skinning = parallel::make(scope, || Skinning::new(device));
            let particles = parallel::make(scope, || ParticlePass::new(device));
            let ao = parallel::make(scope, || AoPass::new(device));
            let reflections = parallel::make(scope, || ReflectionPass::new(device));
            let behind = parallel::make(scope, || BehindPass::new(device));
            let exposure = parallel::make(scope, || ExposurePass::new(device));
            let depth_of_field = parallel::make(scope, || DepthOfFieldPass::new(device));
            let motion_blur = parallel::make(scope, || MotionBlurPass::new(device));
            let lens = parallel::make(scope, || LensPass::new(device));
            let view_blur = parallel::make(scope, || ViewBlurPass::new(device));
            let upscale = parallel::make(scope, || UpscalePass::new(device));
            let sky = parallel::make(scope, || SkyPass::new(device));
            let atmosphere = parallel::make(scope, || AtmospherePass::new(device));
            Ok(Self {
                meshes: meshes.made()?,
                view: view.made()?,
                bloom: bloom.made()?,
                tonemap: tonemap.made()?,
                outline: outline.made()?,
                fog: fog.made()?,
                taa: taa.made()?,
                smaa: None,
                upscale: upscale.made()?,
                view_mode: None,
                trace: None,
                traced: traced.map(parallel::Making::made).transpose()?,
                bounce_light: None,
                sky: sky.made()?,
                atmosphere: atmosphere.made()?,
                lighting: lighting.made()?,
                skinning: skinning.made()?,
                particles: particles.made()?,
                ao: ao.made()?,
                reflections: reflections.made()?,
                behind: behind.made()?,
                exposure: exposure.made()?,
                depth_of_field: depth_of_field.made()?,
                motion_blur: motion_blur.made()?,
                lens: lens.made()?,
                view_blur: view_blur.made()?,
                ui: UiPass::new(device),
                shadow_copies: Vec::new(),
            })
        })
    }
}
