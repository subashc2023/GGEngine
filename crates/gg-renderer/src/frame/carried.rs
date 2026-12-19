//! The images frames carry from one to the next, and the order a frame binds them in.

use std::iter;
use std::sync::Arc;

use gg_core::Result;
use gg_gpu::{Device, Graph, Target};

use crate::atmosphere::AtmosphereData;
use crate::sky::{SkyLight, SkyLit, Source};
use crate::{ao, atmosphere, bounce_light, depth_of_field, fog, reflections, shadow, sky, taa};

/// The images frames carry from one to the next: TAA's history, depth of field's CoC history, the
/// reflections' kept colors, the ambient occlusion's history, the atmosphere's tables, the sky's
/// light, the fog's volume, bounce light's probes and the shadow maps.
///
/// They're kept apart from their passes, because a frame takes their images as targets while
/// recording. A frame binds the sets it uses as its targets after its output and other windows, in
/// that order. This file is the one place the order is written: [`Bound::firsts`] and
/// [`Carried::targets`] each follow it, and debug builds check that they agree.
#[derive(Default)]
pub(crate) struct Carried {
    pub(super) taa: taa::History,
    pub(crate) dof_coc: depth_of_field::History,
    pub(super) reflections: reflections::Images,
    pub(super) ao: ao::History,
    pub(super) tables: atmosphere::Tables,
    pub(super) sky_light: SkyLight,
    pub(super) fog: fog::Volume,
    pub(super) bounce: bounce_light::Images,
    pub(crate) shadows: shadow::Maps,
}

/// Which of [`Carried`]'s sets a frame binds, after its output and `windows` other windows.
#[derive(Clone, Copy)]
pub(super) struct Bound {
    pub(super) windows: usize,
    /// Number of TAA history targets bound this frame (0 when TAA is off; varies with render scale).
    pub(super) taa: usize,
    pub(crate) dof_coc: bool,
    pub(super) reflections: bool,
    pub(super) ao: bool,
    pub(super) tables: bool,
    pub(super) sky_light: bool,
    pub(super) fog: bool,
    pub(super) bounce: bool,
    /// The shadows' still maps, and their moving maps beside them.
    pub(super) shadows: bool,
    pub(super) moving_shadows: bool,
}

/// The index of each of [`Carried`]'s sets' first target in a frame. A set the frame doesn't bind
/// has the index it would have.
#[derive(Clone, Copy)]
pub(super) struct Firsts {
    pub(super) taa: usize,
    pub(crate) dof_coc: usize,
    pub(super) reflections: usize,
    pub(super) ao: usize,
    pub(super) tables: usize,
    pub(super) sky_light: usize,
    pub(super) fog: usize,
    pub(super) bounce: usize,
    pub(super) shadows: usize,
    pub(super) moving_shadows: usize,
}

impl Bound {
    /// Where each set's targets start: after the output and the windows, and after the sets before
    /// it that the frame binds.
    pub(super) fn firsts(self) -> Firsts {
        let after = |first: usize, bound: bool, count: usize| first + if bound { count } else { 0 };
        let taa = 1 + self.windows;
        let dof_coc = taa + self.taa;
        let reflections = after(dof_coc, self.dof_coc, depth_of_field::COC_TARGETS);
        let ao = after(reflections, self.reflections, reflections::TARGETS);
        let tables = after(ao, self.ao, ao::TARGETS);
        let sky_light = after(tables, self.tables, atmosphere::TARGETS);
        let fog = after(sky_light, self.sky_light, sky::TARGETS);
        let bounce = after(fog, self.fog, fog::TARGETS);
        let shadows = after(bounce, self.bounce, bounce_light::TARGETS);
        let moving_shadows = after(shadows, self.shadows, shadow::TARGETS);
        Firsts {
            taa,
            dof_coc,
            reflections,
            ao,
            tables,
            sky_light,
            fog,
            bounce,
            shadows,
            moving_shadows,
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
    /// texture coming to show its image, or the sky turning. For the atmosphere, it's the sun
    /// turning, or the viewer rising or falling past what the light holds. Other frames reuse the
    /// light.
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

    /// The frame's targets: `output`, the `windows`, then each set `bound` names, in order.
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
        output: Target<'a>,
        windows: impl Iterator<Item = Target<'a>>,
    ) -> impl Iterator<Item = Target<'a>> {
        let Self {
            taa,
            dof_coc,
            reflections,
            ao,
            tables,
            sky_light,
            fog,
            bounce,
            shadows,
        } = self;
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
        let reflected = bound.reflections.then(|| reflections.targets());
        let targets = targets.chain(joined(next, firsts.reflections, reflected));
        let targets = targets.chain(joined(next, firsts.ao, bound.ao.then(|| ao.targets())));
        let aired = bound.tables.then(|| tables.targets());
        let targets = targets.chain(joined(next, firsts.tables, aired));
        let lit = bound.sky_light.then(|| sky_light.targets());
        let targets = targets.chain(joined(next, firsts.sky_light, lit));
        let fogged = bound.fog.then(|| fog.targets());
        let targets = targets.chain(joined(next, firsts.fog, fogged));
        let bounced = bound.bounce.then(|| bounce.targets());
        let targets = targets.chain(joined(next, firsts.bounce, bounced));
        let [still, moving] = if bound.shadows {
            shadows.targets(bound.moving_shadows)
        } else {
            [None, None]
        };
        let targets = targets.chain(joined(next, firsts.shadows, still));
        targets.chain(joined(next, firsts.moving_shadows, moving))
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
