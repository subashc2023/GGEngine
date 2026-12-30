//! Unified lazy pipeline preparation: checks everything a planned frame needs and compiles all
//! missing passes, format pipelines, and shader variants in a single `std::thread::scope`.

use std::thread;

use gg_core::Result;
use gg_gpu::{ColorImage, Device, Format, Pipeline, Swapchain};

use super::{
    CanvasOnlyPasses, Decided, Finish, Opaque, ShadowDraw, Shows, ViewPlan, ViewRaster, Viewing,
};
use crate::ao::AoPass;
use crate::atmosphere::AtmospherePass;
use crate::behind::BehindPass;
use crate::bloom::BloomPass;
use crate::bounce_light::{BounceLightPass, ProbePipelines};
use crate::cluster::Lighting;
use crate::depth_of_field::DepthOfFieldPass;
use crate::egui_frame::EguiFrame;
use crate::exposure::ExposurePass;
use crate::fog::FogPass;
use crate::lens::LensPass;
use crate::light::LightSummary;
use crate::mesh::{Culling, MeshPass, Variant, VariantRequest, make_variant};
use crate::motion_blur::MotionBlurPass;
use crate::near::NearPass;
use crate::parallel::{self, Making};
use crate::particles::ParticlePass;
use crate::passes::Passes;
use crate::reflections::ReflectionPass;
use crate::shadow::TILES;
use crate::skin::{SkinPipelines, Skinning};
use crate::sky::SkyPass;
use crate::smaa::SmaaPass;
use crate::taa::{ResolvePipelines, TaaPass};
use crate::trace::TracePass;
use crate::traced::{EmitterPipelines, TracedScene};
use crate::upscale::{self, UpscalePass};
use crate::view::OutlinePass;
use crate::view_blur::ViewBlurPass;
use crate::view_mode::ViewModePass;
use crate::{AmbientOcclusion, Channel, Projection, Reflections, RenderData, ViewMode};

/// Bitset of lazy passes and internal pass pipelines missing before a frame.
#[derive(Clone, Copy, Default)]
struct Need(u64);

/// Declares [`Need`]'s bits by their order, so that no two passes share one.
macro_rules! bits {
    ($($name:ident)*) => {
        #[expect(non_camel_case_types, clippy::upper_case_acronyms, reason = "named as bits are")]
        enum Bit {
            $($name),*
        }

        impl Need {
            $(const $name: u64 = 1 << Bit::$name as u64;)*
        }
    };
}

bits! {
    BLOOM VIEW_BLUR UPSCALE SKY ATMOSPHERE AO REFLECTIONS REFLECTIONS_RT BEHIND EXPOSURE LENS
    OUTLINE SMAA VIEW_MODE TRACE TAA FOG FOG_VOLUME LIGHTING SKINNING PARTICLES
    PARTICLE_DISTANCES DOF_COC DOF_BLUR MOTION_BLUR CULL_BASE CULL_MESHLETS VIEW_SHADING NEAR
    VIEW_NORMALS VIEW_MOTION BEHIND_DOWN VIEW_LAYERS BOUNCE_LIGHT EMITTERS
}

impl Need {
    const EMPTY: Self = Self(0);

    fn set(&mut self, bit: u64) {
        self.0 |= bit;
    }

    fn has(self, bit: u64) -> bool {
        (self.0 & bit) != 0
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Stack-allocated deduplicating set of missing target [`Format`]s.
struct FormatSet<const N: usize> {
    items: [Option<Format>; N],
    len: usize,
}

impl<const N: usize> FormatSet<N> {
    const fn new() -> Self {
        Self {
            items: [None; N],
            len: 0,
        }
    }

    fn push_unique(&mut self, format: Format) {
        if self.items[..self.len].contains(&Some(format)) {
            return;
        }
        assert!(self.len < N, "more distinct target formats than expected");
        self.items[self.len] = Some(format);
        self.len += 1;
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn iter(&self) -> impl Iterator<Item = Format> + '_ {
        self.items[..self.len].iter().flatten().copied()
    }
}

/// Disjoint borrows of `Renderer` needed to prepare missing pipelines before frame acquisition.
pub(super) struct Preparer<'a> {
    pub(super) device: &'a std::sync::Arc<Device>,
    pub(super) passes: &'a mut Passes,
    pub(super) output_format: Format,
    pub(super) window_keys: &'a [u64],
    pub(super) windows: &'a [Swapchain],
    pub(super) visibility_buffer: bool,
}

impl Preparer<'_> {
    /// Ensures every pass, target-format pipeline, and mesh shader variant needed by `planned`,
    /// `finish`, `ui`, and `windows` exists before the frame begins.
    ///
    /// Steady-state frames where everything is already built return immediately with zero heap
    /// allocations and zero thread spawns. Cold frames compile every missing pipeline in parallel
    /// inside a single `std::thread::scope`.
    #[expect(
        clippy::too_many_arguments,
        reason = "inspects every planned stage of the frame before acquisition"
    )]
    pub(super) fn prepare_pipelines(
        self,
        data: &RenderData<'_>,
        decided: &Decided<'_>,
        viewing: &Viewing<'_>,
        light_summary: &LightSummary,
        planned: &ViewPlan<'_>,
        finish: Option<&Finish>,
        ui: Option<&EguiFrame<'_>>,
        windows: &[(u64, EguiFrame<'_>)],
        bounce_retained: bool,
        uploads_assets: bool,
    ) -> Result<()> {
        let mut need = Need::EMPTY;
        let mut tonemap_formats = FormatSet::<3>::new();
        let mut outline_formats = FormatSet::<2>::new();
        let mut view_format = None;
        let mut ui_formats = FormatSet::<8>::new();
        let output_format = self.output_format;

        // Atmosphere and sky prefiltering run for any view frame (including path-traced views).
        if viewing.tables.is_some() && self.passes.atmosphere.is_none() {
            need.set(Need::ATMOSPHERE);
        }
        if (viewing.plan.is_some() || viewing.sky.is_some() || viewing.tables.is_some())
            && self.passes.sky.is_none()
        {
            need.set(Need::SKY);
        }

        let has_emitters =
            (self.passes.traced.as_ref()).is_some_and(TracedScene::has_emitter_pipelines);

        // Finish passes and target-format pipelines.
        if let Some(finish) = finish {
            if finish.view_mode.is_some() && self.passes.view_mode.is_none() {
                need.set(Need::VIEW_MODE);
            }
            if finish.trace.is_some() && self.passes.trace.is_none() {
                need.set(Need::TRACE);
            }
            if finish.trace.is_some() && !has_emitters {
                need.set(Need::EMITTERS);
            }
            if finish.kept.is_none() && !self.passes.tonemap.has(output_format) {
                tonemap_formats.push_unique(output_format);
            }
            if finish.sdr.is_some() && !self.passes.tonemap.has(ColorImage::FORMAT) {
                tonemap_formats.push_unique(ColorImage::FORMAT);
            }
            if finish.hdr.is_some() && !self.passes.tonemap.has(Format::HDR) {
                tonemap_formats.push_unique(Format::HDR);
            }
            if finish.outline.is_some() {
                if self.passes.outline.is_none() {
                    need.set(Need::OUTLINE);
                }
                if finish.sdr.is_some()
                    && !self
                        .passes
                        .outline
                        .as_ref()
                        .is_some_and(|o| o.has(ColorImage::FORMAT))
                {
                    outline_formats.push_unique(ColorImage::FORMAT);
                }
                if finish.hdr.is_some()
                    && !self
                        .passes
                        .outline
                        .as_ref()
                        .is_some_and(|o| o.has(Format::HDR))
                {
                    outline_formats.push_unique(Format::HDR);
                }
            }
        }
        let needs_view = decided.sdr_kept
            || decided.hdr_kept
            || decided.shows == Shows::Pixels
            || ui.is_some_and(EguiFrame::draws_view);
        if needs_view && !self.passes.view.has(output_format) {
            view_format = Some(output_format);
        }
        if ui.is_some_and(|u| !u.is_empty()) && !self.passes.ui.has(output_format) {
            ui_formats.push_unique(output_format);
        }
        for (key, swapchain) in self.window_keys.iter().zip(self.windows) {
            if windows
                .iter()
                .any(|(drawn, w)| drawn == key && !w.is_empty())
            {
                let fmt = swapchain.format();
                if !self.passes.ui.has(fmt) {
                    ui_formats.push_unique(fmt);
                }
            }
        }

        // Planned view / raster passes and mesh shader variants.
        self.passes.missing_variants.clear();
        match planned {
            ViewPlan::Nothing | ViewPlan::Pixels(_) => {}
            ViewPlan::CanvasOnly(canvas_only) => {
                if canvas_only.kept.is_none() && !self.passes.tonemap.has(output_format) {
                    tonemap_formats.push_unique(output_format);
                }
                if canvas_only.sdr.is_some() && !self.passes.tonemap.has(ColorImage::FORMAT) {
                    tonemap_formats.push_unique(ColorImage::FORMAT);
                }
                if canvas_only.hdr.is_some() && !self.passes.tonemap.has(Format::HDR) {
                    tonemap_formats.push_unique(Format::HDR);
                }
                let req = VariantRequest {
                    draws: data.draws,
                    canvas: data.canvas,
                    has_canvas: true,
                    has_draws: false,
                    cull: None,
                    biased: false,
                    visibility: false,
                    shaded: false,
                    depth_prepassed: false,
                    depth_first: false,
                    early_depth: false,
                    early_normals: false,
                    early_motion: false,
                    early_back: false,
                    shadows: false,
                    lamps: false,
                    lamps_cut: false,
                    passing: false,
                    glass_depth: false,
                    glass_front: false,
                    glass_backs: false,
                    uploads_assets: false,
                    anticipate_visibility: false,
                    anticipate_back_faces: false,
                    anticipate_shadows: false,
                };
                self.passes.meshes.collect_needed_variants(
                    &req,
                    &mut self.passes.wanted_variants,
                    &mut self.passes.missing_variants,
                );
            }
            ViewPlan::Kept(kept) => {
                if kept.canvas.is_some() {
                    let req = VariantRequest {
                        draws: data.draws,
                        canvas: data.canvas,
                        has_canvas: true,
                        has_draws: false,
                        cull: None,
                        biased: false,
                        visibility: false,
                        shaded: false,
                        depth_prepassed: false,
                        depth_first: false,
                        early_depth: false,
                        early_normals: false,
                        early_motion: false,
                        early_back: false,
                        shadows: false,
                        lamps: false,
                        lamps_cut: false,
                        passing: false,
                        glass_depth: false,
                        glass_front: false,
                        glass_backs: false,
                        uploads_assets: false,
                        anticipate_visibility: false,
                        anticipate_back_faces: false,
                        anticipate_shadows: false,
                    };
                    self.passes.meshes.collect_needed_variants(
                        &req,
                        &mut self.passes.wanted_variants,
                        &mut self.passes.missing_variants,
                    );
                }
            }
            ViewPlan::View(view) => {
                if view.skin.is_some() && !self.passes.skinning.has_pipeline() {
                    need.set(Need::SKINNING);
                }
                match &view.raster {
                    ViewRaster::None => {}
                    ViewRaster::IdsOnly(ids) => {
                        if let Some(cull) = &ids.cull {
                            if !self.passes.meshes.has_cull_base() {
                                need.set(Need::CULL_BASE);
                            }
                            if cull.by_meshlets() && !self.passes.meshes.has_cull_meshlets() {
                                need.set(Need::CULL_MESHLETS);
                            }
                        }
                        let req = VariantRequest {
                            draws: data.draws,
                            canvas: data.canvas,
                            has_canvas: ids.canvas.is_some(),
                            has_draws: true,
                            cull: ids.cull.as_ref(),
                            biased: false,
                            visibility: false,
                            shaded: true,
                            depth_prepassed: false,
                            depth_first: false,
                            early_depth: false,
                            early_normals: false,
                            early_motion: false,
                            early_back: false,
                            shadows: false,
                            lamps: false,
                            lamps_cut: false,
                            passing: false,
                            glass_depth: false,
                            glass_front: false,
                            glass_backs: false,
                            uploads_assets,
                            anticipate_visibility: false,
                            anticipate_back_faces: false,
                            anticipate_shadows: false,
                        };
                        self.passes.meshes.collect_needed_variants(
                            &req,
                            &mut self.passes.wanted_variants,
                            &mut self.passes.missing_variants,
                        );
                    }
                    ViewRaster::Full(full) => {
                        if let Some(cull) = &full.before.cull {
                            if !self.passes.meshes.has_cull_base() {
                                need.set(Need::CULL_BASE);
                            }
                            if cull.by_meshlets() && !self.passes.meshes.has_cull_meshlets() {
                                need.set(Need::CULL_MESHLETS);
                            }
                        }
                        if full.before.bounce.is_some() {
                            if !(self.passes.bounce_light.as_ref())
                                .is_some_and(BounceLightPass::has_pipelines)
                            {
                                need.set(Need::BOUNCE_LIGHT);
                            }
                            if !has_emitters {
                                need.set(Need::EMITTERS);
                            }
                        }
                        if full.before.particles.is_some()
                            && self.passes.particles.missing(data.draws).any()
                        {
                            need.set(Need::PARTICLES);
                        }
                        if full.before.clusters.is_some() && !self.passes.lighting.has_pipeline() {
                            need.set(Need::LIGHTING);
                        }
                        if matches!(full.drawn.opaque, Opaque::Visibility { .. })
                            && !self.passes.meshes.has_shading()
                        {
                            need.set(Need::VIEW_SHADING);
                        }
                        if matches!(
                            full.drawn.opaque,
                            Opaque::Visibility {
                                layers: Some(_),
                                ..
                            }
                        ) && !self.passes.meshes.has_layered()
                        {
                            need.set(Need::VIEW_LAYERS);
                        }
                        let early = full.drawn.opaque.early();
                        if let Some(early) = early {
                            if early.normals.is_some() && !self.passes.meshes.has_normals() {
                                need.set(Need::VIEW_NORMALS);
                            }
                            if early.motion.is_some() && !self.passes.meshes.has_motion() {
                                need.set(Need::VIEW_MOTION);
                            }
                            if early.ao.is_some() && self.passes.ao.is_none() {
                                need.set(Need::AO);
                            }
                            if early.near.is_some() && self.passes.near.is_none() {
                                need.set(Need::NEAR);
                            }
                            if early.reflections.is_some() {
                                if self.passes.reflections.is_none() {
                                    need.set(Need::REFLECTIONS);
                                }
                                if viewing.rt_reflections
                                    && !self
                                        .passes
                                        .reflections
                                        .as_ref()
                                        .is_some_and(ReflectionPass::has_rt)
                                {
                                    need.set(Need::REFLECTIONS_RT);
                                }
                            }
                        }
                        if full.drawn.fog.is_some() && !self.passes.fog.has_fog() {
                            need.set(Need::FOG);
                        }
                        if viewing.fog_volume.is_some() && !self.passes.fog.has_volume() {
                            need.set(Need::FOG_VOLUME);
                        }
                        if full
                            .drawn
                            .blended
                            .as_ref()
                            .is_some_and(|b| b.distances.is_some())
                            && !self.passes.particles.has_distances()
                        {
                            need.set(Need::PARTICLE_DISTANCES);
                        }
                        if full.drawn.glass.is_some() {
                            if self.passes.behind.is_none() {
                                need.set(Need::BEHIND);
                            }
                            if viewing.rough_glass
                                && !self
                                    .passes
                                    .behind
                                    .as_ref()
                                    .is_some_and(BehindPass::has_down)
                            {
                                need.set(Need::BEHIND_DOWN);
                            }
                        }
                        if full.post.taa.is_some() && !self.passes.taa.has_pipelines() {
                            need.set(Need::TAA);
                        }
                        if full.post.coc.is_some() && !self.passes.depth_of_field.has_coc() {
                            need.set(Need::DOF_COC);
                        }
                        if full.post.smaa.is_some() && self.passes.smaa.is_none() {
                            need.set(Need::SMAA);
                        }
                        if full.post.keep.is_some() && self.passes.reflections.is_none() {
                            need.set(Need::REFLECTIONS);
                        }
                        if full.post.exposure.is_some() && self.passes.exposure.is_none() {
                            need.set(Need::EXPOSURE);
                        }
                        if full.post.focus.is_some() && !self.passes.depth_of_field.has_blur() {
                            need.set(Need::DOF_BLUR);
                        }
                        if full.post.blur.is_some() && !self.passes.motion_blur.has_pipelines() {
                            need.set(Need::MOTION_BLUR);
                        }
                        if (full.post.bloom.is_some() || full.post.defocus.is_some())
                            && self.passes.bloom.is_none()
                        {
                            need.set(Need::BLOOM);
                        }
                        if full.post.lens.is_some() && self.passes.lens.is_none() {
                            need.set(Need::LENS);
                        }
                        if full.post.defocus.is_some() && self.passes.view_blur.is_none() {
                            need.set(Need::VIEW_BLUR);
                        }
                        if full.post.upscale.is_some() && self.passes.upscale.is_none() {
                            need.set(Need::UPSCALE);
                        }

                        let perspective =
                            matches!(data.viewpoint.projection, Projection::Perspective { .. });
                        let will_have_env =
                            data.sky.is_some() || data.atmosphere.is_some() || bounce_retained;
                        let will_reflect =
                            data.reflections.as_ref().is_some_and(Reflections::reflects)
                                && perspective
                                && (will_have_env || !data.lights.is_empty());
                        let will_occlude = data
                            .ambient_occlusion
                            .as_ref()
                            .is_some_and(AmbientOcclusion::darkens)
                            && perspective
                            && will_have_env;
                        let biased = self.device.ignores_anisotropic_bias()
                            && upscale::texture_scale(
                                viewing.size,
                                viewing.view_size,
                                viewing.antialiased,
                            ) != 1.0;
                        let has_shadows = full.before.shadows.as_ref().is_some_and(|s| {
                            s.draws.iter().any(|d| !matches!(d, ShadowDraw::Held))
                                || s.moving
                                    .iter()
                                    .any(|m| m.is_some_and(|m| m.drawn != [0; TILES]))
                        }) || full.before.cover.is_some();

                        let req = VariantRequest {
                            draws: data.draws,
                            canvas: data.canvas,
                            has_canvas: full.post.canvas.is_some(),
                            has_draws: true,
                            cull: full.before.cull.as_ref(),
                            biased,
                            visibility: matches!(full.drawn.opaque, Opaque::Visibility { .. }),
                            shaded: true,
                            depth_prepassed: early.is_some_and(|e| e.depth_shared),
                            depth_first: matches!(full.drawn.opaque, Opaque::DepthFirst { .. }),
                            early_depth: early.is_some_and(|e| e.depth.is_some()),
                            early_normals: early.is_some_and(|e| e.drawn_normals.is_some()),
                            early_motion: early.is_some_and(|e| e.drawn_motion.is_some()),
                            early_back: early.is_some_and(|e| e.back.is_some()),
                            shadows: has_shadows,
                            lamps: full.before.lamps.is_some(),
                            lamps_cut: self.passes.lamp_work.cuts,
                            passing: full
                                .before
                                .shadows
                                .as_ref()
                                .is_some_and(|s| s.passing.is_some()),
                            glass_depth: full
                                .drawn
                                .blended
                                .as_ref()
                                .is_some_and(|b| b.glass_depth.is_some()),
                            glass_front: full
                                .drawn
                                .glass
                                .as_ref()
                                .is_some_and(|g| g.rays.is_some()),
                            glass_backs: full
                                .drawn
                                .glass
                                .as_ref()
                                .is_some_and(|g| g.behind.backs.is_some()),
                            uploads_assets,
                            anticipate_visibility: self.visibility_buffer,
                            anticipate_back_faces: will_reflect,
                            anticipate_shadows: light_summary.shadow_caster.is_some(),
                        };
                        let has_meshlet_runs = self.passes.meshes.collect_needed_variants(
                            &req,
                            &mut self.passes.wanted_variants,
                            &mut self.passes.missing_variants,
                        );

                        // Frame-1 streaming anticipation for passes that become active once
                        // models/sky finish streaming or frame-0 reflection history lands.
                        if has_meshlet_runs && self.visibility_buffer {
                            if !self.passes.meshes.has_shading() {
                                need.set(Need::VIEW_SHADING);
                            }
                            if !self.passes.meshes.has_cull_meshlets() {
                                need.set(Need::CULL_MESHLETS);
                            }
                        }
                        if data.sky.is_some() && self.passes.sky.is_none() {
                            need.set(Need::SKY);
                        }
                        if will_reflect {
                            if self.passes.reflections.is_none() {
                                need.set(Need::REFLECTIONS);
                            }
                            if data.reflections.is_some_and(|r| r.ray_traced)
                                && self.passes.traced.is_some()
                                && !matches!(
                                    data.view_mode,
                                    Some(ViewMode::Shading(Channel::ReflectionRays))
                                )
                                && !self
                                    .passes
                                    .reflections
                                    .as_ref()
                                    .is_some_and(ReflectionPass::has_rt)
                            {
                                need.set(Need::REFLECTIONS_RT);
                            }
                            if full.before.cull.is_some()
                                && self.visibility_buffer
                                && has_meshlet_runs
                                && !self.passes.meshes.has_normals()
                            {
                                need.set(Need::VIEW_NORMALS);
                            }
                        }
                        if will_occlude && full.before.cull.is_some() {
                            if self.passes.ao.is_none() {
                                need.set(Need::AO);
                            }
                            if !will_reflect
                                && self.visibility_buffer
                                && has_meshlet_runs
                                && !self.passes.meshes.has_motion()
                            {
                                need.set(Need::VIEW_MOTION);
                            }
                        }
                    }
                }
            }
        }

        if finish.is_some_and(|finish| finish.outline.is_some()) {
            let missing = &mut self.passes.missing_variants;
            (self.passes.meshes).outlined_variants(&self.passes.outlined, missing);
        }
        (self.passes.meshes).stand_in(&mut self.passes.missing_variants);

        // Fast path: steady-state frames allocate nothing and spawn no threads.
        if need.is_empty()
            && tonemap_formats.is_empty()
            && outline_formats.is_empty()
            && view_format.is_none()
            && ui_formats.is_empty()
            && self.passes.missing_variants.is_empty()
        {
            return Ok(());
        }

        let _zone = gg_core::zone!("prepare pipelines");
        let device = self.device;
        let uses_queries = viewing.uses_queries;
        let built = thread::scope(|scope| {
            let passes = &self.passes;
            let bloom = need
                .has(Need::BLOOM)
                .then(|| parallel::make(scope, || BloomPass::new(device)));
            let view_blur = need
                .has(Need::VIEW_BLUR)
                .then(|| parallel::make(scope, || ViewBlurPass::new(device)));
            let upscale = need
                .has(Need::UPSCALE)
                .then(|| parallel::make(scope, || UpscalePass::new(device)));
            let sky = need
                .has(Need::SKY)
                .then(|| parallel::make(scope, || SkyPass::new(device)));
            let atmosphere = need
                .has(Need::ATMOSPHERE)
                .then(|| parallel::make(scope, || AtmospherePass::new(device)));
            let ao = need
                .has(Need::AO)
                .then(|| parallel::make(scope, || AoPass::new(device)));
            let near = need
                .has(Need::NEAR)
                .then(|| parallel::make(scope, || NearPass::new(device)));
            // The rays' takes longer than the others together.
            let bounce_light = need.has(Need::BOUNCE_LIGHT).then(|| {
                (
                    parallel::make(scope, || BounceLightPass::make_rays(device)),
                    parallel::make(scope, || BounceLightPass::make_probes(device)),
                )
            });
            let emitters = need
                .has(Need::EMITTERS)
                .then(|| parallel::make(scope, || TracedScene::make_emitter_pipelines(device)));
            let reflections = need
                .has(Need::REFLECTIONS)
                .then(|| parallel::make(scope, || ReflectionPass::new(device)));
            let reflections_rt = need
                .has(Need::REFLECTIONS_RT)
                .then(|| parallel::make(scope, || ReflectionPass::make_rt(device)));
            let behind = need
                .has(Need::BEHIND)
                .then(|| parallel::make(scope, || BehindPass::new(device)));
            let behind_down = need
                .has(Need::BEHIND_DOWN)
                .then(|| parallel::make(scope, || BehindPass::make_down(device)));
            let exposure = need
                .has(Need::EXPOSURE)
                .then(|| parallel::make(scope, || ExposurePass::new(device)));
            let lens = need
                .has(Need::LENS)
                .then(|| parallel::make(scope, || LensPass::new(device)));
            let outline = need
                .has(Need::OUTLINE)
                .then(|| parallel::make(scope, || OutlinePass::new(device)));
            let smaa = need
                .has(Need::SMAA)
                .then(|| parallel::make(scope, || SmaaPass::new(device)));
            let view_mode = need
                .has(Need::VIEW_MODE)
                .then(|| parallel::make(scope, || ViewModePass::new(device)));
            let trace = need
                .has(Need::TRACE)
                .then(|| parallel::make(scope, || TracePass::new(device, uses_queries)));
            let taa = need
                .has(Need::TAA)
                .then(|| parallel::make(scope, || TaaPass::make_pipelines(device)));
            let fog = need
                .has(Need::FOG)
                .then(|| parallel::make(scope, || FogPass::make_fog(device)));
            let fog_volume = need
                .has(Need::FOG_VOLUME)
                .then(|| parallel::make(scope, || FogPass::make_volume(device)));
            let lighting = need
                .has(Need::LIGHTING)
                .then(|| parallel::make(scope, || Lighting::make_pipeline(device)));
            let skinning = need
                .has(Need::SKINNING)
                .then(|| parallel::make(scope, || Skinning::make_pipeline(device)));
            let particles = need.has(Need::PARTICLES).then(|| {
                let missing = passes.particles.missing(data.draws);
                parallel::make(scope, move || ParticlePass::make(device, missing))
            });
            let particle_distances = need
                .has(Need::PARTICLE_DISTANCES)
                .then(|| parallel::make(scope, || ParticlePass::make_distances(device)));
            let dof_coc = need
                .has(Need::DOF_COC)
                .then(|| parallel::make(scope, || DepthOfFieldPass::make_coc(device)));
            let dof_blur = need
                .has(Need::DOF_BLUR)
                .then(|| parallel::make(scope, || DepthOfFieldPass::make_blur(device)));
            let motion_blur = need
                .has(Need::MOTION_BLUR)
                .then(|| parallel::make(scope, || MotionBlurPass::make_pipelines(device)));
            let cull_base = need
                .has(Need::CULL_BASE)
                .then(|| parallel::make(scope, || Culling::make_base(device)));
            let cull_meshlets = need
                .has(Need::CULL_MESHLETS)
                .then(|| parallel::make(scope, || Culling::make_meshlets(device)));
            let view_shading = need
                .has(Need::VIEW_SHADING)
                .then(|| parallel::make(scope, || MeshPass::make_shading(device)));
            let view_normals = need
                .has(Need::VIEW_NORMALS)
                .then(|| parallel::make(scope, || MeshPass::make_normals(device)));
            let view_layers = need
                .has(Need::VIEW_LAYERS)
                .then(|| parallel::make(scope, || MeshPass::make_layered(device)));
            let view_motion = need
                .has(Need::VIEW_MOTION)
                .then(|| parallel::make(scope, || MeshPass::make_motion(device)));

            let tonemap_tasks: Vec<(Format, Making<'_, Pipeline>)> = tonemap_formats
                .iter()
                .map(|fmt| (fmt, parallel::make(scope, move || passes.tonemap.make(fmt))))
                .collect();
            let outline_tasks: Vec<(Format, Making<'_, Pipeline>)> = outline_formats
                .iter()
                .map(|fmt| {
                    (
                        fmt,
                        parallel::make(scope, move || OutlinePass::make_format(device, fmt)),
                    )
                })
                .collect();
            let view_task =
                view_format.map(|fmt| (fmt, parallel::make(scope, move || passes.view.make(fmt))));
            let ui_tasks: Vec<(Format, Making<'_, Pipeline>)> = ui_formats
                .iter()
                .map(|fmt| (fmt, parallel::make(scope, move || passes.ui.make(fmt))))
                .collect();
            let variant_tasks: Vec<(usize, Variant, Making<'_, Pipeline>)> = passes
                .missing_variants
                .iter()
                .copied()
                .map(|(idx, variant)| {
                    let source = passes.meshes.shader_source(idx);
                    let task = parallel::make(scope, move || make_variant(device, source, variant));
                    (idx, variant, task)
                })
                .collect();

            let mut tonemap_built = Vec::with_capacity(tonemap_tasks.len());
            for (fmt, task) in tonemap_tasks {
                tonemap_built.push((fmt, task.made()?));
            }
            let mut outline_built = Vec::with_capacity(outline_tasks.len());
            for (fmt, task) in outline_tasks {
                outline_built.push((fmt, task.made()?));
            }
            let view_built = match view_task {
                Some((fmt, task)) => Some((fmt, task.made()?)),
                None => None,
            };
            let mut ui_built = Vec::with_capacity(ui_tasks.len());
            for (fmt, task) in ui_tasks {
                ui_built.push((fmt, task.made()?));
            }
            let mut variants_built = Vec::with_capacity(variant_tasks.len());
            for (idx, variant, task) in variant_tasks {
                variants_built.push((idx, variant, task.made()?));
            }

            Ok::<_, gg_core::Error>(BuiltPipelines {
                bloom: bloom.map(Making::made).transpose()?,
                view_blur: view_blur.map(Making::made).transpose()?,
                upscale: upscale.map(Making::made).transpose()?,
                sky: sky.map(Making::made).transpose()?,
                atmosphere: atmosphere.map(Making::made).transpose()?,
                ao: ao.map(Making::made).transpose()?,
                near: near.map(Making::made).transpose()?,
                bounce_light: match bounce_light {
                    Some((rays, probes)) => Some((rays.made()?, probes.made()?)),
                    None => None,
                },
                emitters: emitters.map(Making::made).transpose()?,
                reflections: reflections.map(Making::made).transpose()?,
                reflections_rt: reflections_rt.map(Making::made).transpose()?,
                behind: behind.map(Making::made).transpose()?,
                behind_down: behind_down.map(Making::made).transpose()?,
                exposure: exposure.map(Making::made).transpose()?,
                lens: lens.map(Making::made).transpose()?,
                outline: outline.map(Making::made).transpose()?,
                smaa: smaa.map(Making::made).transpose()?,
                view_mode: view_mode.map(Making::made).transpose()?,
                trace: trace.map(Making::made).transpose()?,
                taa: taa.map(Making::made).transpose()?,
                fog: fog.map(Making::made).transpose()?,
                fog_volume: fog_volume.map(Making::made).transpose()?,
                lighting: lighting.map(Making::made).transpose()?,
                skinning: skinning.map(Making::made).transpose()?,
                particles: particles.map(Making::made).transpose()?,
                particle_distances: particle_distances.map(Making::made).transpose()?,
                dof_coc: dof_coc.map(Making::made).transpose()?,
                dof_blur: dof_blur.map(Making::made).transpose()?,
                motion_blur: motion_blur.map(Making::made).transpose()?,
                cull_base: cull_base.map(Making::made).transpose()?,
                cull_meshlets: cull_meshlets.map(Making::made).transpose()?,
                view_shading: view_shading.map(Making::made).transpose()?,
                view_normals: view_normals.map(Making::made).transpose()?,
                view_layers: view_layers.map(Making::made).transpose()?,
                view_motion: view_motion.map(Making::made).transpose()?,
                tonemap_built,
                outline_built,
                view_built,
                ui_built,
                variants_built,
            })
        })?;

        // Install all built passes and pipelines into `self.passes`.
        if let Some(pass) = built.bloom {
            self.passes.bloom = Some(pass);
        }
        if let Some(pass) = built.view_blur {
            self.passes.view_blur = Some(pass);
        }
        if let Some(pass) = built.upscale {
            self.passes.upscale = Some(pass);
        }
        if let Some(pass) = built.sky {
            self.passes.sky = Some(pass);
        }
        if let Some(pass) = built.atmosphere {
            self.passes.atmosphere = Some(pass);
        }
        if let Some(pass) = built.ao {
            self.passes.ao = Some(pass);
        }
        if let Some(pass) = built.near {
            self.passes.near = Some(pass);
        }
        if let Some((rays, probes)) = built.bounce_light {
            (self.passes.bounce_light.as_mut())
                .expect("made as the frame decided it")
                .install_pipelines(rays, probes);
        }
        if let Some(pipelines) = built.emitters {
            (self.passes.traced.as_mut())
                .expect("made as the frame decided it")
                .install_emitter_pipelines(pipelines);
        }
        if let Some(pass) = built.reflections {
            self.passes.reflections = Some(pass);
        }
        if let Some(rt) = built.reflections_rt {
            self.passes
                .reflections
                .as_mut()
                .expect("reflection pass installed before RT pipeline")
                .install_rt(rt);
        }
        if let Some(pass) = built.behind {
            self.passes.behind = Some(pass);
        }
        if let Some(down) = built.behind_down {
            self.passes
                .behind
                .as_mut()
                .expect("behind pass installed before downsample pipeline")
                .install_down(down);
        }
        if let Some(pass) = built.exposure {
            self.passes.exposure = Some(pass);
        }
        if let Some(pass) = built.lens {
            self.passes.lens = Some(pass);
        }
        if let Some(pass) = built.outline {
            self.passes.outline = Some(pass);
        }
        if let Some(pass) = built.smaa {
            self.passes.smaa = Some(pass);
        }
        if let Some(pass) = built.view_mode {
            self.passes.view_mode = Some(pass);
        }
        if let Some(pass) = built.trace {
            self.passes.trace = Some(pass);
        }
        if let Some(p) = built.taa {
            self.passes.taa.install_pipelines(p);
        }
        if let Some(p) = built.fog {
            self.passes.fog.install_fog(p);
        }
        if let Some(v) = built.fog_volume {
            self.passes.fog.install_volume(v);
        }
        if let Some(p) = built.lighting {
            self.passes.lighting.install_pipeline(p);
        }
        if let Some(p) = built.skinning {
            self.passes.skinning.install_pipeline(p);
        }
        if let Some(made) = built.particles {
            self.passes.particles.install(made);
        }
        if let Some(p) = built.particle_distances {
            self.passes.particles.install_distances(p);
        }
        if let Some(p) = built.dof_coc {
            self.passes.depth_of_field.install_coc(p);
        }
        if let Some(b) = built.dof_blur {
            self.passes.depth_of_field.install_blur(b);
        }
        if let Some(p) = built.motion_blur {
            self.passes.motion_blur.install_pipelines(p);
        }
        if let Some(b) = built.cull_base {
            self.passes.meshes.install_cull_base(b);
        }
        if let Some(p) = built.cull_meshlets {
            self.passes.meshes.install_cull_meshlets(p);
        }
        if let Some(p) = built.view_shading {
            self.passes.meshes.install_shading(p);
        }
        if let Some(p) = built.view_normals {
            self.passes.meshes.install_normals(p);
        }
        if let Some(p) = built.view_layers {
            self.passes.meshes.install_layered(p);
        }
        if let Some(p) = built.view_motion {
            self.passes.meshes.install_motion(p);
        }
        for (fmt, pipeline) in built.tonemap_built {
            self.passes.tonemap.insert(fmt, pipeline);
        }
        for (fmt, pipeline) in built.outline_built {
            self.passes
                .outline
                .as_mut()
                .expect("outline pass installed before format pipelines")
                .insert(fmt, pipeline);
        }
        if let Some((fmt, pipeline)) = built.view_built {
            self.passes.view.insert(fmt, pipeline);
        }
        for (fmt, pipeline) in built.ui_built {
            self.passes.ui.insert(fmt, pipeline);
        }
        for (idx, variant, pipeline) in built.variants_built {
            self.passes.meshes.install_variant(idx, variant, pipeline);
        }
        Ok(())
    }

    /// Ensures the minimal tonemap, view, UI, and canvas mesh shader pipelines exist for a
    /// canvas/UI fallback frame (`ViewPlan::CanvasOnly` or `ViewPlan::Nothing`).
    pub(super) fn prepare_canvas_only(
        self,
        data: &RenderData<'_>,
        canvas_only: Option<&CanvasOnlyPasses>,
        ui: Option<&EguiFrame<'_>>,
        windows: &[(u64, EguiFrame<'_>)],
    ) -> Result<()> {
        let mut tonemap_formats = FormatSet::<3>::new();
        let mut view_format = None;
        let mut ui_formats = FormatSet::<8>::new();
        let output_format = self.output_format;
        self.passes.missing_variants.clear();

        if let Some(canvas_only) = canvas_only {
            if canvas_only.kept.is_none() && !self.passes.tonemap.has(output_format) {
                tonemap_formats.push_unique(output_format);
            }
            if canvas_only.sdr.is_some() && !self.passes.tonemap.has(ColorImage::FORMAT) {
                tonemap_formats.push_unique(ColorImage::FORMAT);
            }
            if canvas_only.hdr.is_some() && !self.passes.tonemap.has(Format::HDR) {
                tonemap_formats.push_unique(Format::HDR);
            }
            let req = VariantRequest {
                draws: data.draws,
                canvas: data.canvas,
                has_canvas: true,
                has_draws: false,
                cull: None,
                biased: false,
                visibility: false,
                shaded: false,
                depth_prepassed: false,
                depth_first: false,
                early_depth: false,
                early_normals: false,
                early_motion: false,
                early_back: false,
                shadows: false,
                lamps: false,
                lamps_cut: false,
                passing: false,
                glass_depth: false,
                glass_front: false,
                glass_backs: false,
                uploads_assets: false,
                anticipate_visibility: false,
                anticipate_back_faces: false,
                anticipate_shadows: false,
            };
            self.passes.meshes.collect_needed_variants(
                &req,
                &mut self.passes.wanted_variants,
                &mut self.passes.missing_variants,
            );
        }
        let needs_view = canvas_only.is_some_and(|c| c.sdr.is_some() || c.hdr.is_some())
            || ui.is_some_and(EguiFrame::draws_view);
        if needs_view && !self.passes.view.has(output_format) {
            view_format = Some(output_format);
        }
        if ui.is_some_and(|u| !u.is_empty()) && !self.passes.ui.has(output_format) {
            ui_formats.push_unique(output_format);
        }
        for (key, swapchain) in self.window_keys.iter().zip(self.windows) {
            if windows
                .iter()
                .any(|(drawn, w)| drawn == key && !w.is_empty())
            {
                let fmt = swapchain.format();
                if !self.passes.ui.has(fmt) {
                    ui_formats.push_unique(fmt);
                }
            }
        }

        if tonemap_formats.is_empty()
            && view_format.is_none()
            && ui_formats.is_empty()
            && self.passes.missing_variants.is_empty()
        {
            return Ok(());
        }

        let _zone = gg_core::zone!("prepare canvas fallback pipelines");
        let device = self.device;
        let (tonemap_built, view_built, ui_built, variants_built) = thread::scope(|scope| {
            let passes = &self.passes;
            let tonemap_tasks: Vec<(Format, Making<'_, Pipeline>)> = tonemap_formats
                .iter()
                .map(|fmt| (fmt, parallel::make(scope, move || passes.tonemap.make(fmt))))
                .collect();
            let view_task =
                view_format.map(|fmt| (fmt, parallel::make(scope, move || passes.view.make(fmt))));
            let ui_tasks: Vec<(Format, Making<'_, Pipeline>)> = ui_formats
                .iter()
                .map(|fmt| (fmt, parallel::make(scope, move || passes.ui.make(fmt))))
                .collect();
            let variant_tasks: Vec<(usize, Variant, Making<'_, Pipeline>)> = passes
                .missing_variants
                .iter()
                .copied()
                .map(|(idx, variant)| {
                    let source = passes.meshes.shader_source(idx);
                    let task = parallel::make(scope, move || make_variant(device, source, variant));
                    (idx, variant, task)
                })
                .collect();

            let mut tonemap_built = Vec::with_capacity(tonemap_tasks.len());
            for (fmt, task) in tonemap_tasks {
                tonemap_built.push((fmt, task.made()?));
            }
            let view_built = match view_task {
                Some((fmt, task)) => Some((fmt, task.made()?)),
                None => None,
            };
            let mut ui_built = Vec::with_capacity(ui_tasks.len());
            for (fmt, task) in ui_tasks {
                ui_built.push((fmt, task.made()?));
            }
            let mut variants_built = Vec::with_capacity(variant_tasks.len());
            for (idx, variant, task) in variant_tasks {
                variants_built.push((idx, variant, task.made()?));
            }
            Ok::<_, gg_core::Error>((tonemap_built, view_built, ui_built, variants_built))
        })?;

        for (fmt, pipeline) in tonemap_built {
            self.passes.tonemap.insert(fmt, pipeline);
        }
        if let Some((fmt, pipeline)) = view_built {
            self.passes.view.insert(fmt, pipeline);
        }
        for (fmt, pipeline) in ui_built {
            self.passes.ui.insert(fmt, pipeline);
        }
        for (idx, variant, pipeline) in variants_built {
            self.passes.meshes.install_variant(idx, variant, pipeline);
        }
        Ok(())
    }
}

/// Everything compiled in [`Preparer::prepare_pipelines`]'s worker scope, installed on the render
/// thread once all worker threads join.
struct BuiltPipelines {
    bloom: Option<BloomPass>,
    view_blur: Option<ViewBlurPass>,
    upscale: Option<UpscalePass>,
    sky: Option<SkyPass>,
    atmosphere: Option<AtmospherePass>,
    ao: Option<AoPass>,
    near: Option<NearPass>,
    bounce_light: Option<(gg_gpu::ComputePipeline, ProbePipelines)>,
    emitters: Option<EmitterPipelines>,
    reflections: Option<ReflectionPass>,
    reflections_rt: Option<crate::reflections::RtPipelines>,
    behind: Option<BehindPass>,
    behind_down: Option<gg_gpu::ComputePipeline>,
    exposure: Option<ExposurePass>,
    lens: Option<LensPass>,
    outline: Option<OutlinePass>,
    smaa: Option<SmaaPass>,
    view_mode: Option<ViewModePass>,
    trace: Option<TracePass>,
    taa: Option<ResolvePipelines>,
    fog: Option<gg_gpu::ComputePipeline>,
    fog_volume: Option<crate::fog::FogVolume>,
    lighting: Option<gg_gpu::ComputePipeline>,
    skinning: Option<SkinPipelines>,
    particles: Option<crate::particles::Made>,
    particle_distances: Option<gg_gpu::ComputePipeline>,
    dof_coc: Option<gg_gpu::ComputePipeline>,
    dof_blur: Option<crate::depth_of_field::DofPipelines>,
    motion_blur: Option<crate::motion_blur::MotionBlurPipelines>,
    cull_base: Option<crate::mesh::CullBase>,
    cull_meshlets: Option<gg_gpu::ComputePipeline>,
    view_shading: Option<gg_gpu::ComputePipeline>,
    view_normals: Option<gg_gpu::ComputePipeline>,
    view_layers: Option<crate::mesh::Layered>,
    view_motion: Option<gg_gpu::ComputePipeline>,
    tonemap_built: Vec<(Format, Pipeline)>,
    outline_built: Vec<(Format, Pipeline)>,
    view_built: Option<(Format, Pipeline)>,
    ui_built: Vec<(Format, Pipeline)>,
    variants_built: Vec<(usize, Variant, Pipeline)>,
}
