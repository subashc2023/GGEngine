//! What a frame outlines: its draws alone, gathered from the frame's own and the scene's, so that
//! nothing in front of them cuts their shape.

use super::pipelines::Variant;
use super::{MeshPass, Part, Way};
use crate::Draws;
use crate::draws::Run;

/// The draws of what a frame outlines, by what shows their shape.
#[derive(Default)]
pub(crate) struct Outlined {
    /// Those with a depth pipeline: their depth does. It's also the cheaper to draw, and to make
    /// a pipeline for.
    pub(crate) solid: Draws,
    /// The rest, such as sprites, glass and lines: their IDs do.
    pub(crate) shaded: Draws,
}

impl Outlined {
    /// How [`solid`](Self::solid) draws.
    pub(crate) const SOLID: Way = Way::Depth {
        beside_visibility: false,
    };
    /// How [`shaded`](Self::shaded) draws.
    pub(crate) const SHADED: Way = Way::Shaded {
        beside_visibility: false,
        depth_prepassed: false,
        part: Part::Whole,
    };

    /// Forgets every draw, keeping their memory.
    pub(crate) fn clear(&mut self) {
        self.solid.clear();
        self.shaded.clear();
    }

    /// Whether nothing outlined draws.
    pub(crate) fn is_empty(&self) -> bool {
        self.solid.is_empty() && self.shaded.is_empty()
    }
}

impl MeshPass {
    /// Puts in `into`, in place of what it held, the draws of `ids` alone, from `draws` and the
    /// scene as the frame's changes leave it.
    ///
    /// - `ids` are sorted, without 0 or repeats.
    /// - The scene's instances go in as a frame's own draws, which draw without culling.
    /// - A run of particles keeps its emitter's index in `draws`, by which
    ///   [`ParticleDraws`](crate::particles::ParticleDraws) finds it. `into` holds no emitters.
    /// - Skinned meshes draw where the frame's skinning leaves them, so `into` holds no skins.
    ///
    /// It allocates nothing once `into` has held as much.
    pub(crate) fn gather_outlined(&self, ids: &[u64], draws: &Draws, into: &mut Outlined) {
        debug_assert!(
            ids.first() != Some(&0) && ids.is_sorted_by(|a, b| a < b),
            "an outline's IDs are sorted, without 0 or repeats"
        );
        into.clear();
        let _zone = gg_core::zone!("gather outlined");
        let outlines = |id: u64| ids.binary_search(&id).is_ok();
        let shader = |index: u32| self.shaders.get(index as usize).and_then(Option::as_ref);
        let mut put = |run: &Run, transform, id: u64, params: &[u8]| {
            let solid = shader(run.shader).is_some_and(|shader| shader.prepass_depth());
            let draws = if solid {
                &mut into.solid
            } else {
                &mut into.shaded
            };
            draws.push_like(run, transform, id, params);
        };
        self.scene.each_of(ids, |run, transform, id, params| {
            // A shader that isn't there draws nothing.
            if let Some(shader) = shader(run.shader) {
                let run = Run::of(run.mesh, run.shader, run.faces);
                put(&run, transform, id, &params[..shader.params_size]);
            }
        });
        for run in &draws.runs {
            let size = run.params.len() / run.instances.len().max(1);
            for (nth, at) in run.instances.clone().enumerate() {
                let [low, high] = draws.ids[at];
                let id = u64::from(high) << 32 | u64::from(low);
                if outlines(id) {
                    let start = run.params.start + nth * size;
                    let params = &draws.params[start..start + size];
                    put(run, draws.transforms[at], id, params);
                }
            }
        }
        // Neither has a depth pipeline.
        for run in &draws.runs {
            if let Some(index) = run.particles {
                if outlines(draws.particles[index].id) {
                    into.shaded.push_drawn_like(run);
                }
            } else if let Some(slots) = &run.slots {
                let slots = draws.slots[slots.clone()].iter().copied();
                let slots = slots.filter(|&slot| self.kept_sprites.id(slot).is_some_and(outlines));
                into.shaded.push_slots_like(run, slots);
            }
        }
    }

    /// Adds to `missing` the pipelines `outlined` draws by that nothing has made yet, but for
    /// those it already lists.
    pub(crate) fn outlined_variants(
        &self,
        outlined: &Outlined,
        missing: &mut Vec<(usize, Variant)>,
    ) {
        let ways = [
            (&outlined.solid, Outlined::SOLID),
            (&outlined.shaded, Outlined::SHADED),
        ];
        for (draws, way) in ways {
            for run in draws.runs.iter().filter(|run| run.particles.is_none()) {
                let index = run.shader as usize;
                let Some(Some(shader)) = self.shaders.get(index) else {
                    continue;
                };
                let whole = shader.variant_for(way, false, false, false);
                let through = shader.through_variant(way, false, false);
                for variant in [whole, through].into_iter().flatten() {
                    let made = shader.pipelines[variant as usize].is_some();
                    if !made && !missing.contains(&(index, variant)) {
                        missing.push((index, variant));
                    }
                }
            }
        }
    }
}
