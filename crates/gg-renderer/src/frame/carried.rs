//! The images frames carry from one to the next, and the order a frame binds them in.

use std::iter;

use gg_gpu::Target;

use crate::sky::SkyLight;
use crate::{ao, atmosphere, reflections, taa};

/// The images frames carry from one to the next: TAA's history, the reflections' kept colors, the
/// ambient occlusion's history, the atmosphere's tables and the sky's light.
///
/// They're kept apart from their passes, because a frame takes their images as targets while
/// recording. A frame binds the sets it uses as its targets after its output and other windows, in
/// that order. This file is the one place the order is written: [`Bound::firsts`] and
/// [`Carried::targets`] each follow it, and debug builds check that they agree.
#[derive(Default)]
pub(crate) struct Carried {
    pub(super) taa: taa::History,
    pub(super) reflections: reflections::Images,
    pub(super) ao: ao::History,
    pub(super) tables: atmosphere::Tables,
    pub(super) sky_light: SkyLight,
}

/// Which of [`Carried`]'s sets a frame binds, after its output and `windows` other windows.
#[derive(Clone, Copy)]
pub(super) struct Bound {
    pub(super) windows: usize,
    pub(super) taa: bool,
    pub(super) reflections: bool,
    pub(super) ao: bool,
    pub(super) tables: bool,
    pub(super) sky_light: bool,
}

/// The index of each of [`Carried`]'s sets' first target in a frame. A set the frame doesn't bind
/// has the index it would have.
#[derive(Clone, Copy)]
pub(super) struct Firsts {
    pub(super) taa: usize,
    pub(super) reflections: usize,
    pub(super) ao: usize,
    pub(super) tables: usize,
    pub(super) sky_light: usize,
}

impl Bound {
    /// Where each set's targets start: after the output and the windows, and after the sets before
    /// it that the frame binds.
    pub(super) fn firsts(self) -> Firsts {
        let after = |first: usize, bound: bool, count: usize| first + if bound { count } else { 0 };
        let taa = 1 + self.windows;
        let reflections = after(taa, self.taa, taa::TARGETS);
        let ao = after(reflections, self.reflections, reflections::TARGETS);
        let tables = after(ao, self.ao, ao::TARGETS);
        let sky_light = after(tables, self.tables, atmosphere::TARGETS);
        Firsts {
            taa,
            reflections,
            ao,
            tables,
            sky_light,
        }
    }
}

impl Carried {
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
            reflections,
            ao,
            tables,
            sky_light,
        } = self;
        let firsts = bound.firsts();
        let mut next = 1 + bound.windows;
        let next = &mut next;
        let targets = iter::once(output).chain(windows);
        let targets = targets.chain(joined(next, firsts.taa, bound.taa.then(|| taa.targets())));
        let reflected = bound.reflections.then(|| reflections.targets());
        let targets = targets.chain(joined(next, firsts.reflections, reflected));
        let targets = targets.chain(joined(next, firsts.ao, bound.ao.then(|| ao.targets())));
        let aired = bound.tables.then(|| tables.targets());
        let targets = targets.chain(joined(next, firsts.tables, aired));
        let lit = bound.sky_light.then(|| sky_light.targets());
        targets.chain(joined(next, firsts.sky_light, lit))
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
