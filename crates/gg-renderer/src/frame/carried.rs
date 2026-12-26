//! The images frames carry from one to the next, and the order a frame binds them in.

use std::iter;
use std::sync::Arc;

use gg_core::Result;
use gg_gpu::{ColorImage, Device, Graph, Target, Texture as GpuTexture};

use crate::atmosphere::AtmosphereData;
use crate::mesh::MeshPass;
use crate::sky::{SkyLight, SkyLit, Source};
use crate::{
    Antialiasing, Output, RenderData, ShadowQuality, ViewMode, ao, atmosphere, bloom, bounce_light,
    depth_of_field, fog, lamps, near, reflections, shadow, sky, taa, view_blur,
};

/// The images frames carry from one to the next: TAA's history, depth of field's CoC history, the
/// reflections' kept colors, the ambient occlusion's history, the atmosphere's tables, the sky's
/// light, the fog's volume, bounce light's probes and the shadow maps.
///
/// They're kept apart from their passes, because a frame takes their images as targets while
/// recording. A frame binds the sets it uses as its targets after its output and other windows, in
/// that order. This file is the one place the order is written: [`Bound::firsts`] and
/// [`Carried::targets`] each follow it, and debug builds check that they agree.
///
/// Also holds transactionally staged offscreen/pixel targets and [`WorldFallback`] retry state so
/// pre-acquire out-of-memory failures roll back cleanly without mutating live renderer state.
#[derive(Default)]
pub(crate) struct Carried {
    pub(super) taa: taa::History,
    pub(crate) dof_coc: depth_of_field::History,
    pub(super) reflections: reflections::Images,
    pub(super) ao: ao::History,
    pub(super) ao_found: ao::Found,
    pub(super) near: near::Kept,
    pub(super) tables: atmosphere::Tables,
    pub(super) sky_light: SkyLight,
    pub(super) fog: fog::Volume,
    pub(super) bounce: bounce_light::Images,
    pub(crate) shadows: shadow::Maps,
    pub(crate) lamps: lamps::Lamps,
    /// Resized or re-spaced offscreen output staged until `frame.submit()` succeeds.
    pub(super) pending_offscreen: Option<ColorImage>,
    /// Resized `RenderData::pixels` texture staged until `Frames::begin` succeeds.
    pub(super) pending_pixels: Option<GpuTexture>,
    /// Retry backoff and demand tracking while drawing canvas/UI without the world after world OOM.
    pub(super) world_fallback: WorldFallback,
}

/// Carried sets and pass histories whose release is deferred until the frame commits.
///
/// Pre-acquire planning records desired releases here instead of dropping active resources or
/// clearing pass histories before [`gg_gpu::Frames::begin`] succeeds, so a skipped frame preserves
/// all prior history intact.
#[derive(Clone, Copy, Default)]
pub(super) struct DeferredReleases {
    pub(super) taa: bool,
    pub(super) taa_forget: bool,
    pub(super) dof_coc: bool,
    pub(super) dof_coc_forget: bool,
    pub(super) ao: bool,
    pub(super) near: bool,
    pub(super) reflections: bool,
    pub(super) fog: bool,
    pub(super) bounce: bool,
    pub(super) bounce_inactive: bool,
    pub(super) shadows: bool,
    pub(super) lamps: bool,
    pub(super) tables: bool,
    pub(super) sky_light: bool,
    pub(super) particles: bool,
    pub(super) casters: bool,
}

impl DeferredReleases {
    /// Applies carried-image releases after the frame finishes submitting.
    pub(super) fn apply_carried(self, carried: &mut Carried) {
        if self.taa {
            carried.taa.release();
        }
        if self.dof_coc {
            carried.dof_coc.release();
        }
        if self.ao {
            carried.ao.forget();
        }
        if self.near {
            carried.near.history.forget();
        }
        if self.reflections {
            carried.reflections.forget();
        }
        if self.fog {
            carried.fog.forget();
        }
        if self.bounce {
            carried.bounce.forget();
        }
        if self.shadows {
            carried.shadows.release();
        }
        if self.lamps {
            carried.lamps.release();
        }
        if self.tables {
            carried.tables.forget();
        }
        if self.sky_light {
            carried.sky_light.forget();
        }
    }
}

/// Summary of the world's GPU demand used to detect when demand eases during [`WorldFallback`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WorldDemand {
    pub(super) viewport_pixels: u64,
    pub(super) render_scale_milli: u32,
    pub(super) shadow_quality: u8,
    pub(super) world_draws: usize,
    pub(super) scene_slots: usize,
    pub(super) lights: usize,
    pub(super) particles: usize,
    pub(super) effects_mask: u32,
}

impl WorldDemand {
    const EFFECT_TAA: u32 = 1 << 0;
    const EFFECT_SMAA: u32 = 1 << 1;
    const EFFECT_AO: u32 = 1 << 2;
    const EFFECT_REFLECTIONS: u32 = 1 << 3;
    const EFFECT_RT_REFLECTIONS: u32 = 1 << 4;
    const EFFECT_BOUNCE: u32 = 1 << 5;
    const EFFECT_FOG_VOLUME: u32 = 1 << 6;
    const EFFECT_DOF: u32 = 1 << 7;
    const EFFECT_MOTION_BLUR: u32 = 1 << 8;
    const EFFECT_BLOOM: u32 = 1 << 9;
    const EFFECT_ATMOSPHERE: u32 = 1 << 10;
    const EFFECT_SKY: u32 = 1 << 11;
    const EFFECT_PATH_TRACED: u32 = 1 << 12;
    const EFFECT_VIEW_BLUR: u32 = 1 << 13;

    /// Captures the world's current demand from `data`, `meshes`, and `rendered`.
    pub(super) fn capture(
        data: &RenderData<'_>,
        meshes: &MeshPass,
        rendered: [u32; 2],
        traces: bool,
    ) -> Self {
        let mut effects_mask = 0u32;
        match data.antialiasing {
            Antialiasing::Taa => effects_mask |= Self::EFFECT_TAA,
            Antialiasing::Smaa => effects_mask |= Self::EFFECT_SMAA,
            Antialiasing::None => {}
        }
        if data.ambient_occlusion.is_some_and(|ao| ao.darkens()) {
            effects_mask |= Self::EFFECT_AO;
        }
        if let Some(refl) = data.reflections
            && refl.reflects()
        {
            effects_mask |= Self::EFFECT_REFLECTIONS;
            if refl.ray_traced && traces {
                effects_mask |= Self::EFFECT_RT_REFLECTIONS;
            }
        }
        if data.bounce_light.is_some_and(|b| b.lights()) {
            effects_mask |= Self::EFFECT_BOUNCE;
        }
        if data.fog.is_some_and(|fog| fog.volume > 0.0 && fog.shows()) {
            effects_mask |= Self::EFFECT_FOG_VOLUME;
        }
        if data.depth_of_field.is_some() {
            effects_mask |= Self::EFFECT_DOF;
        }
        if data.motion_blur.is_some_and(|m| m.blurs()) {
            effects_mask |= Self::EFFECT_MOTION_BLUR;
        }
        if bloom::blooms(data.bloom, rendered) {
            effects_mask |= Self::EFFECT_BLOOM;
        }
        if data.atmosphere.is_some() {
            effects_mask |= Self::EFFECT_ATMOSPHERE;
        }
        if data.sky.is_some() {
            effects_mask |= Self::EFFECT_SKY;
        }
        if matches!(data.view_mode, Some(ViewMode::PathTraced { .. })) {
            effects_mask |= Self::EFFECT_PATH_TRACED;
        }
        if view_blur::blurs(data.view_blur) {
            effects_mask |= Self::EFFECT_VIEW_BLUR;
        }
        let shadow_quality = match data.shadow_quality {
            ShadowQuality::Low => 0,
            ShadowQuality::High => 1,
            ShadowQuality::VeryHigh => 2,
        };
        let scale = if data.render_scale.is_finite() {
            (data.render_scale.clamp(0.0, 10.0) * 1000.0).round() as u32
        } else {
            1000
        };
        Self {
            viewport_pixels: u64::from(data.viewport.size[0]) * u64::from(data.viewport.size[1]),
            render_scale_milli: scale,
            shadow_quality,
            world_draws: data.draws.transforms.len() + data.draws.slots.len(),
            scene_slots: meshes.scene_slots(),
            lights: data.lights.len(),
            particles: data.draws.particles.len(),
            effects_mask,
        }
    }

    /// Returns whether `self` strictly lowered at least one demand dimension relative to `prev`.
    pub(super) fn eased_from(&self, prev: &Self) -> bool {
        let numeric_dropped = self.viewport_pixels < prev.viewport_pixels
            || self.render_scale_milli < prev.render_scale_milli
            || self.shadow_quality < prev.shadow_quality
            || self.world_draws < prev.world_draws
            || self.scene_slots < prev.scene_slots
            || self.lights < prev.lights
            || self.particles < prev.particles;
        let effects_strict_subset =
            (self.effects_mask & !prev.effects_mask) == 0 && self.effects_mask != prev.effects_mask;
        numeric_dropped || effects_strict_subset
    }
}

/// Retry policy for drawing canvas and UI without the world after world GPU out-of-memory.
///
/// Exponentially backs off retries (`30 -> 60 -> 120 -> 240 -> 300` frames) while retrying
/// immediately on a camera cut or whenever [`WorldDemand::eased_from`] reports reduced demand.
/// After `2` consecutive world OOM attempts, signals eviction of idle carried world images.
#[derive(Default)]
pub(super) struct WorldFallback {
    active: bool,
    warned: bool,
    attempts: u32,
    countdown: u32,
    cooldown: u32,
    last_demand: Option<WorldDemand>,
}

impl WorldFallback {
    /// Initial frames to wait between automatic world retry attempts.
    pub(super) const RETRY_BASE: u32 = 30;
    /// Maximum frames between automatic world retry attempts.
    pub(super) const RETRY_MAX: u32 = 300;

    /// Returns whether this frame should attempt full world rendering or stay in canvas fallback.
    pub(super) fn should_retry(&mut self, demand: WorldDemand, cut: bool) -> bool {
        if !self.active {
            return true;
        }
        if cut
            || self
                .last_demand
                .is_some_and(|prev| demand.eased_from(&prev))
        {
            return true;
        }
        self.countdown = self.countdown.saturating_sub(1);
        self.countdown == 0
    }

    /// Records a world OOM at `demand`, returning `(should_warn, should_evict_world_images)`.
    pub(super) fn record_oom(&mut self, demand: WorldDemand) -> (bool, bool) {
        let first_warn = !self.warned;
        self.warned = true;
        self.active = true;
        self.attempts = self.attempts.saturating_add(1);
        self.cooldown = if self.attempts == 1 {
            Self::RETRY_BASE
        } else {
            self.cooldown.saturating_mul(2).min(Self::RETRY_MAX)
        };
        self.countdown = self.cooldown;
        self.last_demand = Some(demand);
        (first_warn, self.attempts >= 2)
    }

    /// Clears fallback state after a world frame succeeds, returning whether fallback was active.
    pub(super) fn recovered(&mut self) -> bool {
        if !self.active {
            return false;
        }
        *self = Self::default();
        true
    }
}

/// Which of [`Carried`]'s sets a frame binds, after its output and `windows` other windows.
#[derive(Clone, Copy)]
pub(super) struct Bound {
    pub(super) windows: usize,
    /// Number of TAA history targets bound this frame (0 when TAA is off; varies with render scale).
    pub(super) taa: usize,
    pub(crate) dof_coc: bool,
    /// Number of reflections' targets bound this frame, 0 without them.
    pub(super) reflections: usize,
    pub(super) ao: bool,
    pub(super) near: bool,
    pub(super) tables: bool,
    pub(super) sky_light: bool,
    pub(super) fog: bool,
    pub(super) bounce: bool,
    /// The shadows' still maps, and their moving maps beside them.
    pub(super) shadows: bool,
    pub(super) moving_shadows: bool,
    /// The lamps' atlas, and the moving atlas beside it.
    pub(super) lamps: bool,
    pub(super) moving_lamps: bool,
}

impl Bound {
    /// Binds only the main output and `windows` secondary windows, with no carried world targets.
    pub(super) fn canvas_only(windows: usize) -> Self {
        Self {
            windows,
            taa: 0,
            dof_coc: false,
            reflections: 0,
            ao: false,
            near: false,
            tables: false,
            sky_light: false,
            fog: false,
            bounce: false,
            shadows: false,
            moving_shadows: false,
            lamps: false,
            moving_lamps: false,
        }
    }
}

/// The index of each of [`Carried`]'s sets' first target in a frame. A set the frame doesn't bind
/// has the index it would have.
#[derive(Clone, Copy)]
pub(super) struct Firsts {
    pub(super) taa: usize,
    pub(crate) dof_coc: usize,
    pub(super) reflections: usize,
    pub(super) ao: usize,
    pub(super) near: usize,
    pub(super) tables: usize,
    pub(super) sky_light: usize,
    pub(super) fog: usize,
    pub(super) bounce: usize,
    pub(super) shadows: usize,
    pub(super) moving_shadows: usize,
    pub(super) lamps: usize,
}

impl Bound {
    /// Where each set's targets start: after the output and the windows, and after the sets before
    /// it that the frame binds.
    pub(super) fn firsts(self) -> Firsts {
        let after = |first: usize, bound: bool, count: usize| first + if bound { count } else { 0 };
        let taa = 1 + self.windows;
        let dof_coc = taa + self.taa;
        let reflections = after(dof_coc, self.dof_coc, depth_of_field::COC_TARGETS);
        let ao = reflections + self.reflections;
        let near = after(ao, self.ao, ao::TARGETS);
        let tables = after(near, self.near, near::TARGETS);
        let sky_light = after(tables, self.tables, atmosphere::TARGETS);
        let fog = after(sky_light, self.sky_light, sky::TARGETS);
        let bounce = after(fog, self.fog, fog::TARGETS);
        let shadows = after(bounce, self.bounce, bounce_light::TARGETS);
        let moving_shadows = after(shadows, self.shadows, shadow::MAPS);
        let lamps = after(moving_shadows, self.moving_shadows, shadow::CASCADES);
        Firsts {
            taa,
            dof_coc,
            reflections,
            ao,
            near,
            tables,
            sky_light,
            fog,
            bounce,
            shadows,
            moving_shadows,
            lamps,
        }
    }
}

/// What a frame plans of the sets it binds ([`Carried::plan`]).
pub(super) struct Planned {
    pub(super) bound: Bound,
    pub(super) firsts: Firsts,
    /// The atmosphere's tables, if the frame shows an atmosphere.
    pub(super) tables: Option<atmosphere::Plan>,
    /// The sky's prefiltering, if the frame prefilters it.
    pub(super) plan: Option<sky::Plan>,
    /// The sky's light as an earlier frame prefiltered it, in a frame that doesn't.
    pub(super) held: Option<SkyLit>,
}

impl Carried {
    /// Whether a frame with `sky` prefilters the sky's light.
    ///
    /// It does in the first frame to render the view since a change. The change is the sky's
    /// texture coming to show its image. For the atmosphere, it's the sun turning, or the viewer
    /// rising or falling past what the light holds. Other frames reuse the light.
    pub(super) fn prefilters(&self, sky: Option<(Source, f32)>) -> bool {
        sky.is_some_and(|(source, _)| !self.sky_light.holds(&source))
    }

    /// Plans into `graph` the sets `bound` names that frames make: the atmosphere's tables from
    /// `air`, and the sky's light from `sky`, which `bound` takes from [`Carried::prefilters`].
    ///
    /// The view samples the tables, and the sky's cube is made from them.
    pub(super) fn plan(
        &mut self,
        device: &Arc<Device>,
        graph: &mut Graph,
        bound: Bound,
        air: Option<AtmosphereData>,
        sky: Option<(Source, f32)>,
    ) -> Result<Planned> {
        debug_assert_eq!(
            bound.tables,
            air.is_some(),
            "the tables bind with an atmosphere"
        );
        debug_assert_eq!(
            bound.sky_light,
            self.prefilters(sky),
            "the light binds to prefilter"
        );
        let firsts = bound.firsts();
        let tables = match air {
            Some(air) => Some(self.tables.plan(device, graph, firsts.tables, air)?),
            None => None,
        };
        let (plan, held) = match sky {
            Some((source, _)) if bound.sky_light => {
                let sampled = tables.as_ref().map(atmosphere::Plan::sky_view);
                let plan = self
                    .sky_light
                    .plan(device, graph, firsts.sky_light, source, sampled)?;
                (Some(plan), None)
            }
            Some((source, luminance)) => (None, self.sky_light.data(&source, luminance)),
            None => (None, None),
        };
        Ok(Planned {
            bound,
            firsts,
            tables,
            plan,
            held,
        })
    }

    /// Promotes all staged carried replacements into active state after a frame submits.
    pub(super) fn commit(&mut self) {
        self.taa.commit();
        self.dof_coc.commit();
        self.reflections.commit();
        self.ao.commit();
        self.near.history.commit();
        self.tables.commit();
        self.sky_light.commit();
        self.fog.commit();
        self.bounce.commit();
        self.shadows.commit_staged();
        self.lamps.commit_staged();
    }

    /// Discards all staged carried images and pending offscreen/pixels targets on skip or rollback,
    /// leaving every committed active image intact.
    pub(super) fn rollback(&mut self) {
        self.taa.rollback();
        self.dof_coc.rollback();
        self.reflections.rollback();
        self.ao.rollback();
        self.near.history.rollback();
        self.tables.rollback();
        self.sky_light.rollback();
        self.fog.rollback();
        self.bounce.rollback();
        self.shadows.rollback();
        self.lamps.rollback();
        self.pending_offscreen = None;
        self.pending_pixels = None;
    }

    /// Releases all active carried world images once repeated world OOM enters fallback eviction.
    pub(super) fn release_world_images(&mut self) {
        self.taa.release();
        self.dof_coc.release();
        self.reflections.forget();
        self.ao.forget();
        self.near.history.forget();
        self.tables.forget();
        self.sky_light.forget();
        self.fog.forget();
        self.bounce.forget();
        self.shadows.release();
        self.lamps.release();
    }

    /// The frame's targets: `output` (or its staged offscreen replacement), the `windows`, then
    /// each set `bound` names, in order.
    ///
    /// Debug builds assert, as each set joins the chain, that it starts at the index
    /// [`Bound::firsts`] gave it. So reordering either fails in any debug run that binds the sets
    /// moved.
    ///
    /// # Panics
    ///
    /// - A set `bound` names hasn't made its images.
    pub(super) fn targets<'a>(
        &'a mut self,
        bound: Bound,
        output: &'a mut Output,
        windows: impl Iterator<Item = Target<'a>>,
    ) -> impl Iterator<Item = Target<'a>> {
        let Self {
            taa,
            dof_coc,
            reflections,
            ao,
            near,
            tables,
            sky_light,
            fog,
            bounce,
            shadows,
            lamps,
            pending_offscreen,
            ..
        } = self;
        let output = if let Some(image) = pending_offscreen.as_mut() {
            Target::Image(image)
        } else {
            match output {
                Output::Window(swapchain) => Target::Swapchain(swapchain),
                Output::Offscreen(image, ..) => Target::Image(image),
            }
        };
        let firsts = bound.firsts();
        let mut next = 1 + bound.windows;
        let next = &mut next;
        let targets = iter::once(output).chain(windows);
        let taa_targets = if bound.taa > 0 {
            debug_assert_eq!(
                *next, firsts.taa,
                "carried targets out of order with Bound::firsts"
            );
            debug_assert_eq!(
                bound.taa,
                taa.target_count(),
                "Bound::taa disagrees with taa::History::target_count"
            );
            *next += bound.taa;
            Some(taa.targets())
        } else {
            None
        };
        let targets = targets.chain(taa_targets.into_iter().flatten());
        let dof_coc = bound.dof_coc.then(|| dof_coc.targets());
        let targets = targets.chain(joined(next, firsts.dof_coc, dof_coc));
        let reflected = (bound.reflections > 0).then(|| {
            debug_assert_eq!(
                *next, firsts.reflections,
                "carried targets out of order with Bound::firsts"
            );
            *next += bound.reflections;
            reflections.targets()
        });
        let targets = targets.chain(reflected.into_iter().flatten());
        let targets = targets.chain(joined(next, firsts.ao, bound.ao.then(|| ao.targets())));
        let gathered = bound.near.then(|| near.history.targets());
        let targets = targets.chain(joined(next, firsts.near, gathered));
        let aired = bound.tables.then(|| tables.targets());
        let targets = targets.chain(joined(next, firsts.tables, aired));
        let lit = bound.sky_light.then(|| sky_light.targets());
        let targets = targets.chain(joined(next, firsts.sky_light, lit));
        let fogged = bound.fog.then(|| fog.targets());
        let targets = targets.chain(joined(next, firsts.fog, fogged));
        let bounced = bound.bounce.then(|| bounce.targets());
        let targets = targets.chain(joined(next, firsts.bounce, bounced));
        let (still, moving) = if bound.shadows {
            let (still, moving) = shadows.targets(bound.moving_shadows);
            (Some(still), moving)
        } else {
            (None, None)
        };
        let targets = targets.chain(joined(next, firsts.shadows, still));
        let targets = targets.chain(joined(next, firsts.moving_shadows, moving));
        let [still, moving] = if bound.lamps {
            lamps.targets(bound.moving_lamps)
        } else {
            [None, None]
        };
        let one = |target: Option<Target<'a>>| target.map(|target| [target]);
        let targets = targets.chain(joined(next, firsts.lamps, one(still)));
        targets.chain(joined(next, firsts.lamps + lamps::TARGETS, one(moving)))
    }
}

/// `set`, if the frame binds it, as its targets from `next` on, moving `next` past them. Debug
/// builds assert that `next` is `first`.
fn joined<'a, const N: usize>(
    next: &mut usize,
    first: usize,
    set: Option<[Target<'a>; N]>,
) -> impl Iterator<Item = Target<'a>> + use<'a, N> {
    if set.is_some() {
        debug_assert_eq!(
            *next, first,
            "a carried set binds where `Bound::firsts` put it"
        );
        *next += N;
    }
    set.into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline_demand() -> WorldDemand {
        WorldDemand {
            viewport_pixels: 1920 * 1080,
            render_scale_milli: 1000,
            shadow_quality: 2,
            world_draws: 500,
            scene_slots: 1000,
            lights: 16,
            particles: 4,
            effects_mask: WorldDemand::EFFECT_TAA
                | WorldDemand::EFFECT_AO
                | WorldDemand::EFFECT_BLOOM,
        }
    }

    #[test]
    fn world_fallback_exponential_backoff_and_eviction() {
        let mut fallback = WorldFallback::default();
        let demand = baseline_demand();
        assert!(fallback.should_retry(demand, false));
        assert!(!fallback.recovered());

        // Expected cooldown sequence: 30 -> 60 -> 120 -> 240 -> 300 -> 300.
        let expected_cooldowns = [30u32, 60, 120, 240, 300, 300];
        for (attempt, &cooldown) in expected_cooldowns.iter().enumerate() {
            let (warned, evict) = fallback.record_oom(demand);
            assert_eq!(warned, attempt == 0, "warn only on first OOM");
            assert_eq!(evict, attempt >= 1, "evict world images from attempt 2 on");
            for _ in 0..cooldown - 1 {
                assert!(!fallback.should_retry(demand, false));
            }
            assert!(fallback.should_retry(demand, false));
        }

        // Recovery clears state so a future episode warns again and restarts at 30.
        assert!(fallback.recovered());
        assert!(!fallback.recovered());
        let (warned, evict) = fallback.record_oom(demand);
        assert!(warned);
        assert!(!evict);
    }

    #[test]
    fn world_demand_eased_checks_numeric_drop_effects_subset_and_cut() {
        let base = baseline_demand();
        assert!(!base.eased_from(&base));

        // Any numeric dimension strictly decreasing eases demand.
        let mut fewer_pixels = base;
        fewer_pixels.viewport_pixels -= 1;
        assert!(fewer_pixels.eased_from(&base));

        let mut lower_scale = base;
        lower_scale.render_scale_milli = 750;
        assert!(lower_scale.eased_from(&base));

        let mut lower_shadows = base;
        lower_shadows.shadow_quality = 1;
        assert!(lower_shadows.eased_from(&base));

        let mut fewer_draws = base;
        fewer_draws.world_draws = 499;
        assert!(fewer_draws.eased_from(&base));

        let mut fewer_scene = base;
        fewer_scene.scene_slots = 999;
        assert!(fewer_scene.eased_from(&base));

        let mut fewer_lights = base;
        fewer_lights.lights = 15;
        assert!(fewer_lights.eased_from(&base));

        let mut fewer_particles = base;
        fewer_particles.particles = 3;
        assert!(fewer_particles.eased_from(&base));

        // Increasing numbers does not ease demand.
        let mut more_draws = base;
        more_draws.world_draws += 10;
        assert!(!more_draws.eased_from(&base));

        // Strict subset of effects eases demand; adding or swapping effects does not.
        let mut subset_effects = base;
        subset_effects.effects_mask = WorldDemand::EFFECT_TAA | WorldDemand::EFFECT_AO;
        assert!(subset_effects.eased_from(&base));

        let mut swapped_effects = base;
        swapped_effects.effects_mask = WorldDemand::EFFECT_TAA | WorldDemand::EFFECT_DOF;
        assert!(!swapped_effects.eased_from(&base));

        let mut superset_effects = base;
        superset_effects.effects_mask |= WorldDemand::EFFECT_DOF;
        assert!(!superset_effects.eased_from(&base));

        // `cut` triggers immediate retry even when demand hasn't eased.
        let mut fallback = WorldFallback::default();
        fallback.record_oom(base);
        assert!(!fallback.should_retry(base, false));
        assert!(fallback.should_retry(base, true));
        assert!(fallback.should_retry(fewer_scene, false));
    }
}
