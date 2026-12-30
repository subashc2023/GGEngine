//! Plans the game's view's passes into a frame's graph, a stage at a time: what comes before the
//! draws, the draws, the passes after them, and what the view shows.

use gg_core::label;
use gg_gpu::{ComputePass, Graph, ImageId, ImageKind, PassId, RenderPass};

use super::{
    Before, Blended, Canvas, CanvasOnlyPasses, Drawn, EarlyPasses, Finish, FullRaster, Glass,
    IdsRaster, KeptPasses, LampPasses, Lamped, MovingDraw, Opaque, Post, ShadowDraw, ShadowPasses,
    Shadowed, Upscale, ViewPasses, ViewRaster, Viewing, show_missing,
};
use crate::ao::AoPass;
use crate::bloom::BloomPass;
use crate::bounce_light::{self, BounceLightPass};
use crate::cluster::ClusterPlan;
use crate::depth_of_field::DepthOfFieldPass;
use crate::exposure::ExposurePass;
use crate::fog::{Cover, FogPass};
use crate::lens::LensPass;
use crate::mesh::CullPlan;
use crate::motion_blur::MotionBlurPass;
use crate::near::{self, NearPass};
use crate::particles::{self, ParticlePass, ParticlePlan};
use crate::passes::Passes;
use crate::reflections::{GlassRays, MediumPlanInputs, ReflectionPass, RtPlanInputs};
use crate::shadow::{self, CASCADES, MAPS, Moving, Redraw, TILES};
use crate::skin::SkinPlan;
use crate::smaa::SmaaPass;
use crate::taa::{TaaPass, offsets_for};
use crate::tonemap::Look;
use crate::trace::TracePass;
use crate::traced::{TracedPlan, plan_traced};
use crate::view::{Alone, OutlinePass};
use crate::view_blur::ViewBlurPass;
use crate::view_mode::ViewModePass;
use crate::{
    FrameImage, MotionBlur, RenderData, Tonemapper, ao, atmosphere, behind, bloom, depth_of_field,
    fog, lamps, lens, motion_blur, sky, smaa, taa, upscale, view_blur, view_mode,
};

/// `pass`, taking what `cull` keeps, if the frame culls.
fn culled<'g>(cull: Option<&CullPlan>, pass: RenderPass<'g>) -> RenderPass<'g> {
    match cull {
        Some(cull) => cull.drawn(pass),
        None => pass,
    }
}

/// `pass`, reading the skinned meshes' vertices where the skin pass moved them, if it moved any.
fn skinned<'g>(skin: Option<&SkinPlan>, pass: RenderPass<'g>) -> RenderPass<'g> {
    match skin {
        Some(skin) => pass.read_buffer(skin.buffer),
        None => pass,
    }
}

/// `pass`, reading the particles' pool, if the frame draws particles.
fn particled<'g>(particles: Option<&ParticlePlan>, pass: RenderPass<'g>) -> RenderPass<'g> {
    match particles {
        Some(particles) => particles.drawn(pass),
        None => pass,
    }
}

fn sampling<'g>(images: impl Iterator<Item = ImageId>, pass: RenderPass<'g>) -> RenderPass<'g> {
    images.fold(pass, RenderPass::sample)
}

/// `pass`, reading the lights' clusters, if `clusters` bins them.
fn binned<'g>(clusters: Option<&ClusterPlan>, pass: RenderPass<'g>) -> RenderPass<'g> {
    match clusters {
        Some(clusters) => pass.read_buffer(clusters.buffer),
        None => pass,
    }
}

/// Bounce light's kept probe atlases, by debug name, image kind and texel dimensions.
pub(super) const BOUNCE_IMAGES: [(&str, ImageKind, [u32; 2]); bounce_light::TARGETS] = {
    use bounce_light::{NAMES, SIZES};
    [
        (NAMES[0], ImageKind::Hdr, SIZES[0]),
        (NAMES[1], ImageKind::Hdr, SIZES[1]),
        (NAMES[2], ImageKind::Motion, SIZES[2]),
        (NAMES[3], ImageKind::Hdr, SIZES[3]),
    ]
};

/// What the view's passes that shade read besides their targets.
#[derive(Clone, Copy)]
struct Reads<'r> {
    skin: Option<&'r SkinPlan>,
    /// The particles' pool, unless the view shows a part of shading, which draws no particles.
    born: Option<&'r ParticlePlan>,
    clusters: Option<&'r ClusterPlan>,
    maps: [Option<ImageId>; MAPS],
    /// The cascades' maps of what glass lets through, where glass casts.
    passing: Option<[ImageId; CASCADES]>,
    tables: Option<&'r atmosphere::Plan>,
    sky: Option<&'r sky::Plan>,
    /// Bounce light's probes, where the frame takes it.
    probes: Option<[ImageId; bounce_light::TARGETS]>,
    /// The lamps' atlases, where one casts shadows.
    lamps: [Option<ImageId>; 2],
}

impl<'r> Reads<'r> {
    fn new(
        skin: Option<&'r SkinPlan>,
        particles: &'r Option<ParticlePlan>,
        clusters: &'r Option<ClusterPlan>,
        (shadows, lamps): (&Option<ShadowPasses>, Option<LampPasses>),
        bounce: &Option<bounce_light::Plan>,
        data: &RenderData<'_>,
        viewing: &Viewing<'r>,
    ) -> Self {
        Self {
            skin,
            born: particles
                .as_ref()
                .filter(|_| !view_mode::shading(data.view_mode)),
            clusters: clusters.as_ref(),
            maps: (shadows.as_ref()).map_or([None; MAPS], |shadows| shadows.maps),
            passing: (shadows.as_ref())
                .and_then(|shadows| shadows.passing)
                .map(|passing| passing.map(|(_, image)| image)),
            tables: viewing.tables.as_ref(),
            sky: viewing.plan.as_ref(),
            probes: bounce.as_ref().map(bounce_light::Plan::images),
            lamps: lamps.map_or([None; 2], |lamps| lamps.atlases),
        }
    }

    /// What the draws light by: the sky's light as its prefiltering frame left it, the
    /// atmosphere's tables, the shadows, with what glass lets through, the lamps' shadows, and
    /// bounce light's probes.
    fn lit(self) -> impl Iterator<Item = ImageId> + Clone + 'r {
        let tables = self.tables.into_iter().flat_map(atmosphere::Plan::sampled);
        (self.sky.into_iter().flat_map(sky::Plan::sampled))
            .chain(tables)
            .chain(self.maps.into_iter().flatten())
            .chain(self.passing.into_iter().flatten())
            .chain(self.probes.into_iter().flatten())
            .chain(self.lamps.into_iter().flatten())
    }

    /// `pass`, reading all that shading needs: `kept`'s culled runs, the skinned vertices, the
    /// particles' pool, the lights' clusters, what the draws light by, and `early`'s ambient
    /// occlusion and reflections.
    fn shading<'g>(
        self,
        pass: RenderPass<'g>,
        kept: Option<&CullPlan>,
        early: [Option<ImageId>; 4],
    ) -> RenderPass<'g> {
        let pass = particled(self.born, culled(kept, skinned(self.skin, pass)));
        let sampled = self.lit().chain(early.into_iter().flatten());
        binned(self.clusters, sampling(sampled, pass))
    }

    /// `pass`, reading the lights' clusters and what the draws light by, as the canvas does.
    fn canvas<'g>(self, pass: RenderPass<'g>) -> RenderPass<'g> {
        binned(self.clusters, sampling(self.lit(), pass))
    }
}

/// What planning the game's view borrows: the graph, the passes, the last missing image name, and
/// the frame's image list.
pub(super) struct Planner<'a> {
    pub(super) graph: &'a mut Graph,
    pub(super) passes: &'a mut Passes,
    pub(super) missing: &'a mut Option<String>,
    pub(super) images: &'a mut Vec<FrameImage>,
}

impl Planner<'_> {
    /// Plans the game's view's passes into its graph, as `viewing` says the frame renders the view.
    pub(super) fn plan_view(
        mut self,
        data: &RenderData<'_>,
        viewing: &Viewing<'_>,
        shadowed: Option<&Shadowed>,
        lamped: Option<&Lamped>,
    ) -> ViewPasses {
        let _zone = gg_core::zone!();
        self.graph.stage("culling");
        let rays =
            viewing.path_traced == Some(true) || viewing.bounce.is_some() || viewing.rt_reflections;
        let (traced, meshes) = (
            self.passes.traced.as_ref().filter(|_| rays),
            &self.passes.meshes,
        );
        let skin = (self.passes.skinning).plan(
            self.graph,
            data.draws,
            meshes,
            viewing.number,
            |mesh, source| traced?.bound(meshes, mesh, source),
        );
        let (raster, shown) = if viewing.raster_skipped {
            if data.list_images {
                view_mode::list(self.images, self.graph, 0..0);
            }
            (
                ViewRaster::None,
                Showing {
                    colors: None,
                    blurred: false,
                    canvas: None,
                    bloom: None,
                    ids: None,
                    maps: [None; MAPS],
                    probes: None,
                },
            )
        } else if viewing.ids_only {
            let (ids_raster, ids) = self.plan_ids_only(skin.as_ref(), data, viewing);
            (
                ViewRaster::IdsOnly(ids_raster),
                Showing {
                    colors: None,
                    blurred: false,
                    canvas: None,
                    bloom: None,
                    ids: Some(ids),
                    maps: [None; MAPS],
                    probes: None,
                },
            )
        } else {
            let cover = viewing.fog_volume.and_then(|volumed| volumed.cover());
            let mut before =
                self.plan_before(skin.as_ref(), data, viewing, shadowed, lamped, cover);
            let drawn = plan_draws(self.graph, skin.as_ref(), &mut before, data, viewing);
            let Before {
                particles,
                bounce,
                clusters,
                shadows,
                lamps,
                ..
            } = &before;
            let reads = Reads::new(
                skin.as_ref(),
                particles,
                clusters,
                (shadows, *lamps),
                bounce,
                data,
                viewing,
            );
            let (post, colors, ids) = self.plan_post(&drawn, reads, data, viewing);
            let canvas = post.canvas.as_ref().map(|canvas| canvas.colors);
            let shown = Showing {
                colors: Some(colors),
                blurred: post.defocus.is_some(),
                canvas,
                bloom: post.bloom.as_ref().and_then(bloom::Plan::late),
                ids: Some(ids),
                maps: (before.shadows.as_ref()).map_or([None; MAPS], |shadows| shadows.maps),
                probes: before.bounce.as_ref().map(bounce_light::Plan::images),
            };
            (
                ViewRaster::Full(FullRaster {
                    before,
                    drawn,
                    post,
                }),
                shown,
            )
        };
        let born = match &raster {
            ViewRaster::Full(full) => full.before.particles.as_ref(),
            ViewRaster::None | ViewRaster::IdsOnly(_) => None,
        };
        let finish = plan_finish(
            self.graph,
            self.missing,
            shown,
            (skin.as_ref(), born),
            data,
            viewing,
        );
        ViewPasses {
            skin,
            raster,
            finish,
        }
    }

    /// Plans only the minimal raster passes needed to populate the view's IDs at its own size:
    /// view culling (with no shadows or fog cover), forward draws and the canvas.
    fn plan_ids_only(
        &mut self,
        skin: Option<&SkinPlan>,
        data: &RenderData<'_>,
        viewing: &Viewing<'_>,
    ) -> (IdsRaster, ImageId) {
        let graph = &mut *self.graph;
        let size = viewing.view_size;
        let mut cull = (self.passes.meshes.cull_bounds(data.draws, &viewing.lod))
            .map(|bounds| CullPlan::new(graph, bounds, 0));
        graph.stage("visibility");
        let hdr = graph.hdr("view colors", size);
        let ids = view_ids(graph, size, false);
        let motion = graph.motion("view motion", size);
        let lit = graph.lit("view lit", size);
        let depth = graph.depth("view depth", size);
        let first = culled(cull.as_ref(), skinned(skin, graph.render(label!("view"))))
            .clear(hdr, data.clear_color)
            .ids(ids)
            .motion(motion)
            .lit(lit)
            .depth(depth)
            .add();
        let second = cull.as_mut().map(|cull| {
            cull.second_pass(graph, depth, size);
            cull.drawn(skinned(skin, graph.render(label!("view second"))))
                .keep(hdr)
                .keep(ids)
                .keep(motion)
                .keep(lit)
                .keep(depth)
                .add()
        });
        let canvas = plan_canvas(graph, data, viewing, ids, |pass| pass);
        if data.list_images {
            view_mode::list(self.images, graph, 0..0);
        }
        (
            IdsRaster {
                cull,
                first,
                second,
                canvas,
            },
            ids,
        )
    }

    /// Plans what comes before the view's first pass (besides skinning), in order: the particles'
    /// births, which the drawing passes read; the culling of the view's opaque runs, the cascades'
    /// casters and what covers the fog; the shadows; the fog's cover; then the lights' binning.
    ///
    /// The culling and the binning run on the compute queue where there's one. The binning runs
    /// beside the shadows.
    ///
    /// `shadowed` has the frame's cascades, if it casts shadows, and what it draws of each one's
    /// kept maps. A still map drawn in part is drawn into one scratch map, which the frame's parts
    /// share one after another, and copied from there. Then each moving map takes its tiles from
    /// its still map, and what moves is drawn over them where the map holds them.
    ///
    /// `cover` is what covers the fog, if the frame fits one. It's drawn afresh, as a cascade's map
    /// drawn whole is.
    fn plan_before(
        &mut self,
        skin: Option<&SkinPlan>,
        data: &RenderData<'_>,
        viewing: &Viewing<'_>,
        shadowed: Option<&Shadowed>,
        lamped: Option<&Lamped>,
        cover: Option<Cover>,
    ) -> Before {
        let graph = &mut *self.graph;
        let passes = &mut *self.passes;
        let particles = passes.particles.plan(graph, data.draws);
        // A frame culls only for the cascades whose maps it draws: once for a still map it draws,
        // and once for what moves over a moving map. Then once for the glass that casts in them
        // all, and once for the fog's cover.
        let drawn = shadowed.map_or(0, |shadowed| {
            let views = shadowed.steps.iter().map(|step| {
                let moves = (step.moving).is_some_and(|moving| moving.drawn != [0; TILES]);
                usize::from(step.still != Redraw::Hold) + usize::from(moves)
            });
            views.sum::<usize>() + usize::from(shadowed.passing)
        }) + usize::from(cover.is_some());
        let mut bounds = passes.meshes.cull_bounds(data.draws, &viewing.lod);
        if let Some(bounds) = bounds.as_mut().filter(|_| viewing.visibility_buffer) {
            passes.meshes.stand_in_for_layers(bounds);
        }
        let cull = bounds.map(|bounds| CullPlan::new(graph, bounds, drawn));
        graph.stage("probes");
        let runs_rt_reflections = viewing.rt_reflections && cull.is_some();
        let traced = (viewing.bounce.is_some() || runs_rt_reflections).then(|| {
            plan_traced(
                graph,
                skin.map(SkinPlan::buffer),
                viewing.emitter_room,
                viewing.baking,
                viewing.uses_queries,
                viewing.bounce.is_some(),
            )
        });
        let bounce = viewing.bounce.map(|state| {
            let sky = viewing.plan.iter().flat_map(sky::Plan::sampled);
            let emitter_tree = traced
                .as_ref()
                .and_then(TracedPlan::emitter_tree)
                .expect("before-view traced scene planned with emitters for bounce light");
            BounceLightPass::plan_before(
                graph,
                state,
                sky,
                skin.map(SkinPlan::buffer),
                emitter_tree,
            )
        });
        graph.stage("shadows");
        let shadows = shadowed.map(|shadowed| {
            let labels = [
                label!("shadow cascade 0"),
                label!("shadow cascade 1"),
                label!("shadow cascade 2"),
                label!("shadow cascade 3"),
                label!("shadow past cascades"),
            ];
            let copies = [
                label!("shadow cascade 0 tiles"),
                label!("shadow cascade 1 tiles"),
                label!("shadow cascade 2 tiles"),
                label!("shadow cascade 3 tiles"),
                label!("shadow past cascades tiles"),
            ];
            let moving_copies = [
                label!("shadow cascade 0 still"),
                label!("shadow cascade 1 still"),
                label!("shadow cascade 2 still"),
                label!("shadow cascade 3 still"),
            ];
            let moving_labels = [
                label!("shadow cascade 0 moving"),
                label!("shadow cascade 1 moving"),
                label!("shadow cascade 2 moving"),
                label!("shadow cascade 3 moving"),
            ];
            let size = shadowed.cascades.map_size();
            let read = shadowed.cascades.names().len();
            let mut maps: [_; MAPS] =
                std::array::from_fn(|i| (i < read).then(|| graph.target(shadowed.first + i)));
            let mut scratch = None;
            let draws = std::array::from_fn(|i| {
                let drawing = |pass| culled(cull.as_ref(), skinned(skin, pass)).add();
                let Some(map) = maps[i] else {
                    return ShadowDraw::Held;
                };
                match shadowed.steps[i].still {
                    Redraw::Hold => ShadowDraw::Held,
                    Redraw::Fresh => ShadowDraw::Map {
                        pass: drawing(graph.render(labels[i]).depth(map)),
                        tiles: None,
                    },
                    Redraw::Whole(tiles) => ShadowDraw::Map {
                        pass: drawing(graph.render(labels[i]).depth(map)),
                        tiles: Some(tiles),
                    },
                    Redraw::Part(tiles) => {
                        let scratch =
                            *scratch.get_or_insert_with(|| graph.depth(shadow::SCRATCH, size));
                        // Only the texels its tiles are copied from are cleared, drawn and stored.
                        let origin = shadowed.cascades.origin(i);
                        let (first, extent) = shadow::bounds(&tiles, origin, size[0]);
                        let pass = (graph.render(labels[i]).depth(scratch)).within(first, extent);
                        let pass = drawing(pass);
                        let copy = graph.copy_depth(copies[i], scratch, map);
                        ShadowDraw::Part { pass, copy, tiles }
                    }
                }
            });
            let moving = std::array::from_fn(|i| {
                let Moving { copied, drawn } = shadowed.steps[i].moving?;
                // The view reads the moving map in the still map's place.
                let still = maps[i]?;
                let map = graph.target(shadowed.moving_first + i);
                maps[i] = Some(map);
                let copy =
                    (copied != [0; TILES]).then(|| graph.copy_depth(moving_copies[i], still, map));
                // A pass for each stretch of the map the tiles are in, over what the map holds
                // there.
                let mut passes = [None; 4];
                let mut stretches = passes.iter_mut();
                shadow::pieces(&drawn, shadowed.cascades.origin(i), size[0], |piece| {
                    let pass = (graph.render(moving_labels[i]).keep_depth(map))
                        .within(piece.first, piece.size);
                    let pass = culled(cull.as_ref(), skinned(skin, pass)).add();
                    *stretches.next().expect("a map has four stretches") = Some((pass, piece));
                });
                Some(MovingDraw {
                    copy,
                    copied,
                    drawn,
                    passes,
                })
            });
            // What glass lets through, each cascade's afresh, tested against the map the view
            // reads.
            let passing = shadowed.passing.then(|| {
                let labels = [
                    label!("shadow cascade 0 passing"),
                    label!("shadow cascade 1 passing"),
                    label!("shadow cascade 2 passing"),
                    label!("shadow cascade 3 passing"),
                ];
                let size = shadowed.cascades.passing_size();
                std::array::from_fn(|i| {
                    let image = graph.hdr(shadow::PASSING_NAMES[i], size);
                    let pass = graph.render(labels[i]).clear(image, [0.0; 4]);
                    // Every cascade's, so the frame's data lists them all, as the view's does.
                    let pass = (maps.into_iter().flatten()).fold(pass, RenderPass::sample);
                    let pass = culled(cull.as_ref(), skinned(skin, pass)).add();
                    (pass, image)
                })
            });
            ShadowPasses {
                cascades: shadowed.cascades,
                maps,
                draws,
                moving,
                passing,
            }
        });
        let cover = cover.map(|cover| {
            let image = graph.depth("fog cover", cover.size());
            let pass = graph.render(label!("fog cover")).depth(image);
            let pass = culled(cull.as_ref(), skinned(skin, pass)).add();
            (pass, image)
        });
        // The lamps' tiles: what holds still into a scratch map, copied into the atlas; then the
        // atlas's own tiles under what moves, and what moves over them.
        let lamps = lamped.map(|lamped| {
            let atlas = graph.target(lamped.first);
            let still = lamped.still.map(|(first, extent)| {
                let scratch = graph.depth(lamps::SCRATCH, lamped.scratch);
                let pass = graph.render(label!("lamp shadows")).depth(scratch);
                let pass = skinned(skin, pass.within(first, extent)).add();
                let copy = graph.copy_depth(label!("lamp shadow tiles"), scratch, atlas);
                (pass, copy)
            });
            let over = lamped.moving.then(|| graph.target(lamped.first + 1));
            let moving = over.zip(lamped.movers).map(|(over, (first, extent))| {
                let copy = graph.copy_depth(label!("lamp shadows still"), atlas, over);
                let pass = graph.render(label!("lamp shadows moving")).keep_depth(over);
                (copy, skinned(skin, pass.within(first, extent)).add())
            });
            LampPasses {
                still,
                moving,
                atlases: [Some(atlas), over],
                faces: lamped.faces,
                size: lamped.size,
                pixel: 1.0 / viewing.lod.pixels_per_unit,
            }
        });
        let clusters = passes.lighting.plan(graph);
        Before {
            lamps,
            particles,
            cull,
            traced,
            bounce,
            clusters,
            shadows,
            cover,
        }
    }

    /// Plans the passes after the draws, in [`RenderData`]'s order, and the canvas. Returns them,
    /// then the colors and IDs the view shows at its own size.
    ///
    /// What each pass writes into:
    ///
    /// - TAA: one of its images, at the view's own size. It also writes the view's colors apart if
    ///   what follows writes over them in place, because the next frame resolves against what only
    ///   the resolve wrote, or if they're read back. SMAA: colors of its own, with no history.
    /// - The passes after antialiasing run at [`Viewing::post_size`], reading depth and motion at
    ///   the drawn size.
    /// - Depth of field: those colors. Motion blur and the lens: their own, because they read the
    ///   pixels round each.
    /// - Bloom: the colors the view shows. Where only the tonemapping reads them after, it writes
    ///   none: the tonemapping blends the bloom in ([`bloom::Late`]).
    /// - The view's blur: its own.
    /// - The upscale, where the view is drawn below its size: colors of its own at the view's size,
    ///   unless TAA resolved at it, and IDs of their own where they're read.
    /// - The canvas: colors of its own, at the view's own size, which its tonemapping lays over it.
    ///
    /// Reflections keep the colors before all of these, so a reflection holds none of them. Depth
    /// of field and motion blur come before bloom, like Unreal orders them.
    fn plan_post(
        &mut self,
        drawn: &Drawn,
        reads: Reads<'_>,
        data: &RenderData<'_>,
        viewing: &Viewing<'_>,
    ) -> (Post, ImageId, ImageId) {
        let graph = &mut *self.graph;
        let taa_pass = &self.passes.taa;
        let depth_of_field = &self.passes.depth_of_field;
        let images = &mut *self.images;
        let Viewing {
            size,
            most,
            view_size,
            post_size,
            upscaled,
            ids_read,
            number,
            antialiased,
            smaa,
            reflected,
            resolved,
            taa_fresh,
            dof_coc,
            dof_coc_fresh,
            dof_coc_first,
            reflections_first,
            read_light,
            ..
        } = *viewing;
        let Drawn {
            hdr,
            ids,
            motion,
            lit,
            depth,
            ..
        } = *drawn;
        let circle = (data.depth_of_field)
            .and_then(|focus| depth_of_field::Circle::new(focus, &data.viewpoint, post_size));
        let blur = data.motion_blur.filter(MotionBlur::blurs);
        let lensed = data.lens.shows();
        let routing = post_routing(
            data,
            post_size,
            circle.is_some(),
            blur.is_some(),
            upscaled,
            read_light,
        );
        // Where the antialiasing's images start among the graph's own. A frame showing an image,
        // drawn without antialiasing, doesn't make them, so the image list leaves them out and
        // offers only what a show finds.
        let unlisted_from = data.list_images.then(|| graph.images().count());
        graph.stage("antialiasing");
        let offsets = offsets_for(size, most, view_size);
        let taa = antialiased.then(|| {
            let drawn = [hdr, depth, motion];
            taa_pass.plan(
                graph,
                resolved,
                number,
                size,
                view_size,
                offsets,
                drawn,
                routing.taa_apart,
                taa_fresh,
            )
        });
        let coc = taa
            .as_ref()
            .zip(circle.filter(depth_of_field::Circle::uses_depth))
            .filter(|_| dof_coc)
            .map(|(taa_plan, circle)| {
                depth_of_field.plan_coc(
                    graph,
                    dof_coc_first,
                    number,
                    circle,
                    size,
                    view_size,
                    offsets,
                    depth,
                    motion,
                    taa_plan.prev_depth(),
                    dof_coc_fresh,
                )
            });
        debug_assert_eq!(
            coc.is_some(),
            dof_coc,
            "temporal CoC resolve planned iff its carried history is bound"
        );
        let taa_keep_depth = taa
            .as_ref()
            .map(|taa_plan| TaaPass::plan_keep_depth(graph, taa_plan));
        let smaa = smaa.then(|| SmaaPass::plan(graph, hdr, size));
        let unlisted = unlisted_from.map_or(0..0, |from| from..graph.images().count());
        graph.stage("post");
        let shown = taa.as_ref().map_or(hdr, taa::Plan::shown);
        let shown = smaa.as_ref().map_or(shown, smaa::Plan::shown);
        // A frame showing something in place of the view's light keeps nothing. The next reflects
        // what the last frame showing that light kept.
        let keep = (reflected).filter(|_| data.view_mode.is_none()).map(|_| {
            let first = reflections_first;
            ReflectionPass::plan_keep(graph, first, depth, shown, post_size, size)
        });
        // The view is metered as resolved, before the camera's passes, bloom and the canvas. The
        // reasons: the canvas's UI isn't lit, blurring keeps about the mean of what it blurs, and a
        // lens's vignette and grain shouldn't move the exposure.
        let from_viewport = data.from_viewport;
        let metered = data.auto_exposure.is_some() && data.view_mode.is_none();
        let exposure =
            metered.then(|| ExposurePass::plan(graph, shown, lit, post_size, from_viewport));
        let focus = circle.map(|circle| {
            DepthOfFieldPass::plan(
                graph,
                circle,
                shown,
                depth,
                coc.as_ref().map(depth_of_field::CocPlan::image),
                post_size,
                size,
            )
        });
        let blur = blur
            .map(|blur| MotionBlurPass::plan(graph, blur, [shown, depth, motion], post_size, size));
        let shown = blur.as_ref().map_or(shown, motion_blur::Plan::blurred);
        let bloom = routing
            .runs_bloom
            .then(|| BloomPass::plan(graph, shown, post_size, data.bloom, routing.late));
        let lens = lensed.then(|| LensPass::plan(graph, data.lens, shown, post_size));
        let shown = lens.as_ref().map_or(shown, lens::Plan::lensed);
        let defocus = ViewBlurPass::plan(graph, data.view_blur, shown, post_size);
        let shown = defocus.as_ref().map_or(shown, view_blur::Plan::blurred);
        // A view drawn below its size has IDs of its own size for the canvas, drawn by the nearest
        // texel where they're read. Its colors are upscaled too, unless TAA resolved them at its
        // size.
        let scaled = size != view_size;
        let colors = upscaled.then(|| graph.hdr(UPSCALED, view_size));
        let ids_upscaled = scaled.then(|| view_ids(graph, view_size, true));
        let upscale = ids_upscaled
            .filter(|_| upscaled || ids_read)
            .map(|ids_upscaled| {
                let pass = match colors {
                    Some(colors) => {
                        let pass = graph.render(label!("upscale")).sample(shown);
                        let pass = pass.clear(colors, data.clear_color);
                        if ids_read {
                            pass.sample(ids).ids(ids_upscaled)
                        } else {
                            pass
                        }
                    }
                    None => (graph.render(label!("upscale ids")))
                        .sample(ids)
                        .ids_alone(ids_upscaled),
                };
                Upscale {
                    pass: pass.add(),
                    sampled: (colors.map(|_| shown), ids_read.then_some(ids)),
                }
            });
        let (shown, ids) = (colors.unwrap_or(shown), ids_upscaled.unwrap_or(ids));
        let canvas = plan_canvas(graph, data, viewing, ids, |pass| reads.canvas(pass));
        if data.list_images {
            view_mode::list(images, graph, unlisted);
        }
        let post = Post {
            taa,
            coc,
            taa_keep_depth,
            smaa,
            keep,
            exposure,
            focus,
            blur,
            bloom,
            lens,
            defocus,
            upscale,
            canvas,
        };
        (post, shown, ids)
    }
}

/// Plans the frame's own passes into `graph`, and returns the first.
///
/// The first draws into `output`, cleared to `clear`: the view, sampling `view_shows`, then the
/// UI. Then come `windows` more, one into each other window that draws UI, in their order, as
/// `window_passes` lists them.
pub(super) fn plan_frame(
    graph: &mut Graph,
    output: ImageId,
    clear: [f32; 4],
    view_shows: impl IntoIterator<Item = ImageId>,
    windows: usize,
    window_passes: &mut Vec<PassId>,
) -> PassId {
    graph.stage("post");
    let pass = view_shows
        .into_iter()
        .fold(
            graph.render(label!("frame")).clear(output, clear),
            RenderPass::sample,
        )
        .add();
    window_passes.clear();
    let black = [0.0, 0.0, 0.0, 1.0];
    // After the output's target, the windows' in their order.
    for target in 1..=windows {
        let target = graph.target(target);
        window_passes.push(graph.render(label!("window")).clear(target, black).add());
    }
    pass
}

/// Plans a fallback view drawing only the canvas over black when the world didn't fit in GPU
/// memory.
pub(super) fn plan_canvas_only(
    graph: &mut Graph,
    data: &RenderData<'_>,
    view_size: [u32; 2],
    sdr_kept: bool,
    hdr_kept: bool,
    hdr_output: bool,
) -> CanvasOnlyPasses {
    graph.stage("post");
    let colors = graph.hdr("canvas colors", view_size);
    let ids = view_ids(graph, view_size, false);
    let pass = graph
        .render(label!("canvas"))
        .clear(colors, [0.0, 0.0, 0.0, 1.0])
        .ids(ids)
        .add();
    let canvas = Canvas { pass, colors };
    let look = Look {
        tonemapper: Tonemapper::None,
        blurred: false,
        display: data.display,
        sharpness: 0.0,
        grading: 0,
    };
    let tonemapped = |graph: &mut Graph, label, image| {
        let tonemap = graph
            .render(label)
            .clear(image, [0.0, 0.0, 0.0, 1.0])
            .sample(colors);
        (image, tonemap.add())
    };
    let sdr = sdr_kept.then(|| {
        let image = graph.color("view", view_size);
        tonemapped(graph, label!("tonemap"), image)
    });
    let hdr = hdr_kept.then(|| {
        let image = graph.hdr("view hdr", view_size);
        tonemapped(graph, label!("tonemap hdr"), image)
    });
    let read_view = data.read_view.then(|| {
        let image = sdr.expect("kept to be read back").0;
        graph.read_image(label!("read view"), image)
    });
    let kept = if hdr_output {
        hdr.map(|(image, _)| image)
    } else {
        sdr.map(|(image, _)| image)
    };
    CanvasOnlyPasses {
        canvas,
        look,
        sdr,
        hdr,
        kept,
        read_view,
    }
}

/// The name of the blurred view's colors at its own size, in the graph of a frame that draws it,
/// as `upscaled` says whether the upscale pass drew its colors. They're the last image written
/// before the canvas.
pub(super) fn blurred_view(upscaled: bool) -> &'static str {
    if upscaled {
        UPSCALED
    } else {
        view_blur::DEFOCUSED
    }
}

/// The upscaled view's colors.
const UPSCALED: &str = "view upscaled";

/// The view's IDs at its own size: what its canvas draws over.
fn view_ids(graph: &mut Graph, view_size: [u32; 2], upscaled: bool) -> ImageId {
    let name = if upscaled {
        "view ids upscaled"
    } else {
        "view ids"
    };
    graph.ids(name, view_size)
}

/// Plans a view that shows the blurred colors an earlier frame left ([`kept_view`]): its canvas,
/// and what the view shows. `upscaled` says whether that frame's upscale pass drew them.
///
/// [`kept_view`]: crate::kept_view
pub(super) fn plan_kept(
    graph: &mut Graph,
    missing: &mut Option<String>,
    data: &RenderData<'_>,
    viewing: &Viewing<'_>,
    upscaled: bool,
) -> KeptPasses {
    let view_size = viewing.view_size;
    graph.stage("post");
    let colors = graph.held(blurred_view(upscaled), view_size);
    let ids = view_ids(graph, view_size, upscaled);
    let canvas = plan_canvas(graph, data, viewing, ids, |pass| pass);
    let showing = Showing {
        colors: Some(colors),
        blurred: true,
        canvas: canvas.as_ref().map(|canvas| canvas.colors),
        // The colors an earlier frame left bloomed before it blurred them.
        bloom: None,
        ids: Some(ids),
        maps: [None; MAPS],
        probes: None,
    };
    KeptPasses {
        canvas,
        finish: plan_finish(graph, missing, showing, (None, None), data, viewing),
    }
}

/// Plans the canvas's pass, if it has draws: into colors of its own, and over the view's `ids`.
/// `reads` adds what its draws read.
///
/// The IDs are cleared unless something reads them after, so that a GPU that draws by tiles neither
/// loads them nor stores them. Its pipelines write them either way.
fn plan_canvas(
    graph: &mut Graph,
    data: &RenderData<'_>,
    viewing: &Viewing<'_>,
    ids: ImageId,
    reads: impl for<'g> FnOnce(RenderPass<'g>) -> RenderPass<'g>,
) -> Option<Canvas> {
    if data.canvas.is_empty() {
        return None;
    }
    let colors = graph.hdr("canvas colors", viewing.view_size);
    let pass = reads(graph.render(label!("canvas"))).clear(colors, [0.0, 0.0, 0.0, 1.0]);
    let pass = if viewing.ids_read {
        pass.keep(ids)
    } else {
        pass.ids(ids)
    };
    Some(Canvas {
        pass: pass.add(),
        colors,
    })
}

/// Plans the view's draws: what's opaque, through a visibility buffer or not, the ambient occlusion
/// and reflections it needs drawn first, its fog, and what blends.
fn plan_draws(
    graph: &mut Graph,
    skin: Option<&SkinPlan>,
    before: &mut Before,
    data: &RenderData<'_>,
    viewing: &Viewing<'_>,
) -> Drawn {
    let Viewing {
        size,
        number,
        plan,
        fogged,
        visibility_buffer,
        glassy,
        bends,
        splits,
        occluded,
        occluded_against,
        occlusion_size,
        occlusion_found,
        traced,
        rt_reflections,
        reflections_first,
        occlusion_first,
        near,
        near_first,
        ..
    } = *viewing;
    let emitter_tree = before.traced.as_ref().and_then(TracedPlan::emitter_tree);
    let Before {
        lamps,
        particles,
        cull,
        bounce,
        clusters,
        shadows,
        cover,
        ..
    } = before;
    let reads = Reads::new(
        skin,
        particles,
        clusters,
        (shadows, *lamps),
        bounce,
        data,
        viewing,
    );
    let hdr = graph.hdr("view colors", size);
    let ids = view_ids(graph, size, false);
    // Motion is drawn every frame, antialiased or not, like the IDs, so one pipeline draws each
    // shader. ARCHITECTURE.md's Rendering says why.
    let motion = graph.motion("view motion", size);
    let lit = graph.lit("view lit", size);
    let depth = graph.depth("view depth", size);
    // Adds a view pass named `label` that draws over those before it and shades as it draws.
    let shading =
        |graph: &mut Graph, label, kept: Option<&CullPlan>, early: [Option<ImageId>; 4]| {
            let pass = reads.shading(graph.render(label), kept, early);
            pass.keep(hdr)
                .keep(ids)
                .keep(motion)
                .keep(lit)
                .keep(depth)
                .add()
        };
    let visibility = (cull.as_ref())
        .filter(|cull| visibility_buffer && cull.by_meshlets())
        .map(|_| graph.visibility("view visibility", size));
    // The gather tilts its light to the shading's normals, as reflections' rays leave about them.
    let normal = traced.is_some() || near.is_some();
    let early = cull.is_some() && (occluded.is_some() || normal);
    let by_indices = (cull.as_ref()).is_some_and(CullPlan::by_indices);
    let by_indices_without_normals =
        (cull.as_ref()).is_some_and(CullPlan::by_indices_without_normals);
    let depth_first = early && visibility.is_none();
    let depth_shared = depth_first || (early && by_indices && !by_indices_without_normals);
    let opaque_depth = (early && visibility.is_some() && by_indices && by_indices_without_normals)
        .then(|| graph.depth("opaque depth", size));
    let shades = visibility.is_none() && !depth_first;
    graph.stage(if shades { "shading" } else { "visibility" });
    let first = match (visibility, depth_first) {
        (Some(visibility), _) => {
            let first = skinned(skin, graph.render(label!("view visibility")));
            let first = culled(cull.as_ref(), first);
            first.visibility(visibility).ids(ids).depth(depth)
        }
        (None, true) => {
            let first = skinned(skin, graph.render(label!("opaque depth")));
            culled(cull.as_ref(), first).depth(depth)
        }
        (None, false) => {
            let first = reads.shading(graph.render(label!("view")), cull.as_ref(), [None; 4]);
            first
                .clear(hdr, data.clear_color)
                .ids(ids)
                .motion(motion)
                .lit(lit)
                .depth(depth)
        }
    };
    let first = first.add();
    // Where the view culls, its second pass draws over its first. It runs once the depth pyramid
    // is built from the first pass's depth and the culling's second pass has culled against the
    // pyramid. It draws what the culling's second pass kept. Without a visibility buffer, it also
    // draws the runs the culling doesn't cull.
    let second = cull.as_mut().map(|cull| {
        cull.second_pass(graph, depth, size);
        match (visibility, depth_first) {
            (Some(visibility), _) => {
                let second = skinned(skin, graph.render(label!("view visibility second")));
                cull.drawn(second)
                    .keep(visibility)
                    .keep(ids)
                    .keep(depth)
                    .add()
            }
            (None, true) => {
                let label = label!("opaque depth second");
                let second = cull.drawn(skinned(skin, graph.render(label)));
                second.keep(depth).add()
            }
            (None, false) => shading(graph, label!("view second"), Some(&*cull), [None; 4]),
        }
    });
    let cull = cull.as_ref();
    let early = early.then(|| {
        graph.stage("occlusion");
        let rest = visibility.filter(|_| by_indices).map(|_| {
            let rest = culled(cull, skinned(skin, graph.render(label!("opaque depth"))));
            match opaque_depth {
                Some(opaque_depth) => rest.depth(opaque_depth).add(),
                None => rest.keep(depth).add(),
            }
        });
        let normals = (visibility.filter(|_| normal).zip(cull)).map(|(visibility, cull)| {
            let normals = graph.normals("view normals", size);
            let find = graph.compute(label!("view normals")).sample(visibility);
            let pass = cull.shaded(find).overwrite(normals).overwrite(motion).add();
            (pass, normals)
        });
        let motion_pass = (visibility
            .filter(|_| occluded.is_some() && !normal)
            .zip(cull))
        .map(|(visibility, cull)| {
            let find = graph.compute(label!("view motion")).sample(visibility);
            cull.shaded(find).overwrite(motion).add()
        });
        let opaque_motion = opaque_depth.map(|_| graph.motion("opaque motion", size));
        let drawn_normals = if normal {
            if depth_first {
                let normals = graph.normals("opaque normals", size);
                let draw = culled(cull, skinned(skin, graph.render(label!("opaque normals"))));
                Some((
                    draw.clear(normals, [0.0; 4])
                        .motion(motion)
                        .keep(depth)
                        .add(),
                    normals,
                ))
            } else if let Some(opaque_depth) = opaque_depth {
                let opaque_motion = opaque_motion.expect("opaque motion pairs with opaque depth");
                let normals = graph.normals("opaque normals", size);
                let draw = culled(cull, skinned(skin, graph.render(label!("opaque normals"))));
                Some((
                    draw.clear(normals, [0.0; 4])
                        .motion(opaque_motion)
                        .keep(opaque_depth)
                        .add(),
                    normals,
                ))
            } else if by_indices {
                let (_, shared_normals) = normals.expect("visibility normals built before drawn");
                let draw = culled(cull, skinned(skin, graph.render(label!("opaque normals"))));
                Some((
                    draw.keep(shared_normals).keep(motion).keep(depth).add(),
                    shared_normals,
                ))
            } else {
                None
            }
        } else {
            None
        };
        let drawn_motion = if occluded.is_some() && !normal {
            if depth_first {
                let draw = culled(cull, skinned(skin, graph.render(label!("opaque motion"))));
                Some(draw.clear(motion, [0.0; 4]).keep(depth).add())
            } else if let Some(opaque_depth) = opaque_depth {
                let opaque_motion = opaque_motion.expect("opaque motion pairs with opaque depth");
                let draw = culled(cull, skinned(skin, graph.render(label!("opaque motion"))));
                Some(draw.clear(opaque_motion, [0.0; 4]).keep(opaque_depth).add())
            } else if by_indices {
                let draw = culled(cull, skinned(skin, graph.render(label!("opaque motion"))));
                Some(draw.keep_color(motion).keep(depth).add())
            } else {
                None
            }
        } else {
            None
        };
        let back = traced.is_some().then(|| {
            let back = graph.depth("opaque back depth", size);
            let draw = skinned(skin, graph.render(label!("opaque back faces")));
            (culled(cull, draw).depth(back).add(), back)
        });
        let depths = [depth, opaque_depth.unwrap_or(depth)];
        let early_motion = normals.is_some() || motion_pass.is_some();
        let motions = match opaque_motion {
            Some(opaque_motion) => [Some(motion), Some(opaque_motion)],
            None => [Some(motion), Some(motion)],
        };
        let ao = occluded.map(|_| {
            // Under bounce light it's another measure, which no history of the other says anything of.
            let against =
                occluded_against.filter(|_| occlusion_found.lit == reads.probes.is_some());
            let lit = reads.probes.map(|probes| ao::Lit {
                images: (reads.sky.into_iter().flat_map(sky::Plan::sampled)).chain(probes),
                kept: occlusion_found.light,
            });
            AoPass::plan(
                graph,
                depths,
                motions,
                size,
                occlusion_size,
                occlusion_first,
                number,
                against,
                lit,
            )
        });
        // Each depth's, as they pair. When visibility shares its normals image with drawn runs,
        // pass it once in slot 0 so `ReflectionPass::plan` doesn't attach the image twice.
        let found = if depth_shared && visibility.is_some() {
            [normals.map(|(_, normals)| normals), None]
        } else {
            [normals, drawn_normals].map(|pair| pair.map(|(_, normals)| normals))
        };
        let sky_irradiance = viewing.plan.as_ref().map(|plan| plan.sampled()[1]);
        let aerial = viewing.tables.as_ref().map(atmosphere::Plan::aerial);
        let read = RtPlanInputs {
            skin: reads.skin.map(SkinPlan::buffer),
            clusters: reads.clusters.map(|clusters| clusters.buffer),
            shadows: reads.maps,
            passing: reads.passing,
            bounce: reads.probes,
            lamps: reads.lamps,
            sky: reads.sky.map(sky::Plan::sampled),
            aerial,
        };
        let rays_read = (rt_reflections || near.is_some()).then_some(read);
        let scene = rays_read.as_ref().zip(emitter_tree);
        let gathered = (near.zip(scene)).map(|(near, (scene, emitter_tree))| {
            let inputs = near::Inputs {
                depths,
                motions,
                normals: [normals, drawn_normals].map(|pair| pair.map(|(_, normals)| normals)),
                view: size,
                size: near.size,
                first: near_first,
                frame: number,
                against: near.against,
                emitter_tree,
            };
            graph.stage("near light");
            NearPass::plan(graph, &inputs, scene)
        });
        // The back faces are drawn whenever the view traces reflections.
        let reflections = back.map(|(_, back)| {
            let prev_fog = traced
                .filter(|(_, prev)| prev.is_some_and(|prev| prev.fog_volumed))
                .and(viewing.fog_volume)
                .map(|volumed| {
                    let (sums, far_sky) = volumed.prev_targets();
                    debug_assert_eq!(sums, viewing.fog_first + 2);
                    (graph.target(sums), graph.target(far_sky))
                });
            let medium = MediumPlanInputs {
                prev_fog,
                sky_irradiance,
                aerial,
                air: (viewing.fog_volume.filter(|_| !rt_reflections)).map(|_| read),
            };
            let rt_inputs = rays_read.filter(|_| rt_reflections);
            graph.stage("reflections");
            ReflectionPass::plan(
                graph,
                reflections_first,
                traced.is_some_and(|(_, kept)| kept.is_some()),
                depths,
                back,
                found,
                motions,
                medium,
                size,
                viewing.lobes,
                rt_inputs,
            )
        });
        EarlyPasses {
            depth: rest,
            normals,
            motion: motion_pass,
            drawn_normals,
            drawn_motion,
            early_motion,
            depth_shared,
            back,
            ao,
            near: gathered,
            reflections,
            rays: rays_read,
        }
    });
    let sampled_early = early.as_ref().map_or([None; 4], EarlyPasses::sampled);
    graph.stage("shading");
    let opaque = match (visibility.zip(cull), second, early) {
        (Some((visibility, cull)), Some(second), early) => {
            let early_motion = early.as_ref().is_some_and(|early| early.early_motion);
            // The second keeps what the first shaded, and shades over it.
            let mut shading_pass = |label, kept: bool| {
                let shade = graph.compute(label).sample(visibility);
                let shade = (reads.lit().chain(sampled_early.into_iter().flatten()))
                    .fold(shade, ComputePass::sample);
                let shade = match reads.clusters {
                    Some(clusters) => shade.read_buffer(clusters.buffer),
                    None => shade,
                };
                let written = [Some(hdr), Some(lit), (!early_motion).then_some(motion)];
                let written = written.into_iter().flatten();
                let shade = written.fold(cull.shaded(shade), |shade, image| {
                    if kept {
                        shade.write(image)
                    } else {
                        shade.overwrite(image)
                    }
                });
                shade.add()
            };
            let shade = shading_pass(label!("view shading"), false);
            let layers = (cull.layered()).then(|| shading_pass(label!("view layers"), true));
            let rest = shading(graph, label!("view rest"), Some(cull), sampled_early);
            Opaque::Visibility {
                visibility,
                first,
                second,
                early,
                shade,
                layers,
                rest,
            }
        }
        (None, Some(second), Some(early)) => {
            let view = reads.shading(graph.render(label!("view")), cull, sampled_early);
            let view = view
                .clear(hdr, data.clear_color)
                .ids(ids)
                .motion(motion)
                .lit(lit);
            let view = view.keep(depth).add();
            Opaque::DepthFirst {
                first,
                second,
                early,
                view,
            }
        }
        (None, second, None) => Opaque::Forward { first, second },
        (_, None, _) => {
            unreachable!("only a view that culls has a visibility buffer or early passes")
        }
    };
    // Before the fog, so near things' light holds none of it. A frame showing something in place of the
    // view's light keeps none, and leaves what the last one kept.
    let light = (opaque.early().and_then(|early| early.ao.as_ref()))
        .filter(|_| data.view_mode.is_none())
        .and_then(|plan| AoPass::plan_light(graph, plan, hdr));
    graph.stage("fog and glass");
    // Bounce light's cascades stand round what the view shows nearest, from opaque depth.
    let focus = bounce
        .as_ref()
        .map(|bounce| BounceLightPass::plan_focus(graph, bounce, depth, size));
    // Soft particles fade by distances, where they draw and something is opaque: only what's
    // culled writes depth.
    let soft = reads.born.is_some() && cull.is_some() && particles::soft(data.draws);
    let distances = soft.then(|| ParticlePass::plan_distances(graph, depth, size));
    let fog = fogged.then(|| {
        let sky_light = plan.iter().flat_map(sky::Plan::sampled);
        let clusters = reads.clusters.map(|clusters| clusters.buffer);
        let covered = cover.map(|(_, image)| image);
        let volume = (viewing.fog_volume).map(|volumed| (volumed, reads.lit(), clusters, covered));
        FogPass::plan(graph, size, depth, hdr, sky_light, volume)
    });
    let volume_images = fog.as_ref().and_then(fog::Plan::volume_images);
    // Where what blends splits at glass, it draws apart, after the nearest glass's depth: what's
    // behind the glass before the copy of what's behind it, and the rest with the glass.
    let blended = (fog.is_some() || distances.is_some() || splits).then(|| {
        let glass_depth = splits.then(|| {
            let image = graph.depth("glass depth", size);
            let draw = culled(cull, skinned(skin, graph.render(label!("glass depth"))));
            (draw.depth(image).add(), image)
        });
        let pass = reads.shading(graph.render(label!("view blended")), cull, sampled_early);
        let sampled = (volume_images.into_iter().flat_map(|(s, f)| [s, f]))
            .chain(distances.map(|(_, image)| image))
            .chain(glass_depth.map(|(_, image)| image));
        let pass = sampling(sampled, pass);
        Blended {
            distances,
            glass_depth,
            pass: pass
                .keep(hdr)
                .keep(ids)
                .keep(motion)
                .keep(lit)
                .keep(depth)
                .add(),
        }
    });
    // Glass reads the view as drawn before it: what it reflects, and what glass that bends light
    // lets through. The pass that draws glass splits there: the view's colors and depth are
    // copied, and a pass of its own draws the glass and what blends after it, except what blends
    // behind it where that splits. Before the copy, the back faces of solids' glass that bends
    // light draw into a depth and normals of their own, then what's past them into an image.
    let glass = glassy.then(|| {
        let backs = bends.then(|| {
            let back_depth = graph.depth("glass back depth", size);
            let back_normals = graph.normals("glass back normals", size);
            let draw = skinned(skin, graph.render(label!("glass back faces")));
            let draw = culled(cull, draw).clear(back_normals, [0.0; 4]);
            let pass = draw.depth(back_depth).add();
            let beyond = graph.hdr("glass beyond", size);
            let draw = skinned(skin, graph.render(label!("glass beyond")));
            let draw = culled(cull, draw)
                .sample(back_depth)
                .sample(back_normals)
                .sample(depth);
            behind::Backs {
                pass,
                depth: back_depth,
                normals: back_normals,
                beyond_pass: draw.clear(beyond, [0.0; 4]).add(),
                beyond,
            }
        });
        let behind = behind::Plan::new(graph, hdr, depth, size, backs, viewing.rough_glass);
        // What the nearest glass reflects off the view, by the rays opaque mirrors take.
        let scene = opaque.early().and_then(|early| early.rays);
        let rays = (scene.filter(|_| rt_reflections)).map(|scene| {
            GlassRays::plan(graph, depth, size, &scene, |pass| {
                culled(cull, skinned(skin, pass))
            })
        });
        let pass = reads.shading(graph.render(label!("view glass")), cull, sampled_early);
        let fading = blended.as_ref().and_then(|blended| blended.distances);
        let glass_depth = blended.as_ref().and_then(|blended| blended.glass_depth);
        let sampled = (behind.sampled())
            .chain(volume_images.into_iter().flat_map(|(s, f)| [s, f]))
            .chain(fading.map(|(_, image)| image))
            .chain(glass_depth.map(|(_, image)| image))
            .chain((rays.iter()).flat_map(|rays| [rays.depth, rays.surfaces, rays.reflected]));
        let pass = sampling(sampled, pass);
        Glass {
            behind,
            rays,
            pass: pass
                .keep(hdr)
                .keep(ids)
                .keep(motion)
                .keep(lit)
                .keep(depth)
                .add(),
        }
    });
    Drawn {
        hdr,
        ids,
        motion,
        lit,
        depth,
        opaque,
        light,
        focus,
        fog,
        blended,
        glass,
    }
}

/// What the view shows at its own size after all its passes, for its tonemapping.
struct Showing {
    /// The rasterized view colors, if raster ran.
    colors: Option<ImageId>,
    /// Whether the view is blurred.
    blurred: bool,
    canvas: Option<ImageId>,
    /// The bloom the tonemapping blends into the colors.
    bloom: Option<bloom::Late>,
    /// The view's IDs at its own size, if drawn.
    ids: Option<ImageId>,
    /// The frame's shadow maps, which are targets: the graph finds none of them by name.
    maps: [Option<ImageId>; MAPS],
    /// Bounce light's probe atlases, which are targets: the graph finds none of them by name.
    probes: Option<[ImageId; bounce_light::TARGETS]>,
}

/// Plans what the view shows: `showing` with its canvas over it, or an image the frame makes or
/// paths traced in its place, tonemapped, then outlined and read back.
///
/// `skin` and `born` are the skinned vertices and the particles that what's outlined draws.
fn plan_finish(
    graph: &mut Graph,
    missing: &mut Option<String>,
    showing: Showing,
    (skin, born): (Option<&SkinPlan>, Option<&ParticlePlan>),
    data: &RenderData<'_>,
    viewing: &Viewing<'_>,
) -> Finish {
    let Viewing {
        view_size,
        image_shown,
        path_traced,
        uses_queries,
        emitter_room,
        baking,
        read_light,
        plan,
        sdr_kept,
        hdr_kept,
        ..
    } = *viewing;
    let ids = showing.ids;
    // In place of all that, the view may show an image the frame makes: the last of its name added
    // so far. Or it shows paths traced, sampling the sky's light where the frame prefilters it, or
    // black if the renderer traces nothing.
    let view_mode = match (image_shown, path_traced) {
        (Some(name), _) => {
            // A kept shadow map shows as it's kept: its box from its place, round its edges.
            let map = shadow::NAMES.iter().position(|map| *map == name);
            let map = map.and_then(|i| Some((showing.maps[i]?, ImageKind::Depth)));
            let probe = BOUNCE_IMAGES
                .iter()
                .position(|&(probe, ..)| probe == name)
                .and_then(|i| Some((showing.probes?[i], BOUNCE_IMAGES[i].1)));
            let found = graph.image_named(name).or(map).or(probe);
            show_missing(missing, name, found.is_some());
            Some(ViewModePass::plan(graph, found, view_size))
        }
        (None, Some(false)) => Some(ViewModePass::plan(graph, None, view_size)),
        (None, _) => None,
    };
    let trace = (path_traced == Some(true)).then(|| {
        graph.stage("paths");
        let sky = plan.iter().flat_map(sky::Plan::sampled);
        TracePass::plan(
            graph,
            view_size,
            sky,
            skin.map(SkinPlan::buffer),
            emitter_room,
            baking,
            uses_queries,
            read_light,
        )
    });
    graph.stage("post");
    // What's shown in the view's place shows without the canvas.
    let own = Look {
        tonemapper: data.tonemapper,
        blurred: false,
        display: data.display,
        sharpness: 0.0,
        grading: 0,
    };
    let (shown, canvas, bloom, look, grades) = match (&view_mode, &trace) {
        (Some(plan), _) => {
            let tonemapper = plan.tonemapper(data.tonemapper);
            (plan.shown(), None, None, Look { tonemapper, ..own }, false)
        }
        (None, Some(plan)) => (plan.shown(), None, None, own, false),
        (None, None) => {
            // What the upscale pass drew is sharpened, unless it's blurred.
            let sharpened = viewing.upscaled && !showing.blurred;
            let look = Look {
                blurred: showing.blurred,
                sharpness: if sharpened { upscale::SHARPNESS } else { 0.0 },
                ..own
            };
            let colors = showing
                .colors
                .expect("a view showing its own colors drew them");
            let grades = !data.color_grading.is_identity();
            (colors, showing.canvas, showing.bloom, look, grades)
        }
    };
    let read_ids = (viewing.picks_read).then(|| {
        let ids = ids.expect("picks read IDs the view drew");
        graph.read_ids(label!("read ids"), ids)
    });
    let tonemapped = |graph: &mut Graph, label, image| {
        // Cleared as a graph's own image is first written, though the pass writes every pixel.
        let tonemap = (graph.render(label))
            .clear(image, data.clear_color)
            .sample(shown);
        let level = bloom.map(|bloom| bloom.level);
        let tonemap = (canvas.into_iter().chain(level)).fold(tonemap, RenderPass::sample);
        (image, tonemap.add())
    };
    let sdr = sdr_kept.then(|| {
        let image = graph.color("view", view_size);
        tonemapped(graph, label!("tonemap"), image)
    });
    let hdr = hdr_kept.then(|| {
        let image = graph.hdr("view hdr", view_size);
        tonemapped(graph, label!("tonemap hdr"), image)
    });
    // The outline draws into the view's images. So the view shows outlined wherever it shows, and
    // as it's read back.
    let images = [sdr, hdr].map(|kept| kept.map(|(image, _)| image));
    let outline = viewing.outlines.map(|shades| {
        let alone = plan_alone(graph, view_size, shades, skin, born);
        OutlinePass::plan(graph, images, alone, view_size)
    });
    let [color, floats] = images;
    let read_view = (data.read_view)
        .then(|| graph.read_image(label!("read view"), color.expect("kept to be read back")));
    // Paths traced are read back by their own pass's plan.
    let read_light =
        (read_light && trace.is_none()).then(|| graph.read_image(label!("read light"), shown));
    let kept = if viewing.light.hdr() { floats } else { color };
    Finish {
        view_mode,
        trace,
        shown,
        canvas,
        bloom,
        grades,
        look,
        sdr,
        hdr,
        kept,
        read_ids,
        outline,
        read_view,
        read_light,
    }
}

/// Plans the passes that draw what's outlined alone, at the view's own size: what its depth shows,
/// then the rest where it `shades`.
///
/// The rest's pipelines write all that the view's draws do. Only its IDs are read.
fn plan_alone(
    graph: &mut Graph,
    size: [u32; 2],
    shades: bool,
    skin: Option<&SkinPlan>,
    born: Option<&ParticlePlan>,
) -> Alone {
    let depth = graph.depth("outlined depth", size);
    let solid = skinned(skin, graph.render(label!("outlined depth")));
    let solid = solid.depth(depth).add();
    let shaded = shades.then(|| {
        let colors = graph.hdr("outlined colors", size);
        let ids = graph.ids("outlined ids", size);
        let motion = graph.motion("outlined motion", size);
        let lit = graph.lit("outlined lit", size);
        let pass = particled(born, skinned(skin, graph.render(label!("outlined"))));
        let pass = pass.clear(colors, [0.0; 4]).ids(ids).motion(motion);
        let pass = pass.lit(lit).keep(depth);
        (pass.add(), ids)
    });
    Alone {
        solid,
        depth,
        shaded,
    }
}

/// Post-processing routing for bloom and TAA's separate output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PostRouting {
    runs_bloom: bool,
    late: bool,
    taa_apart: bool,
}

/// Decides whether bloom runs, whether tonemapping blends it late, and whether TAA must write the
/// view's colors apart from its history image.
fn post_routing(
    data: &RenderData<'_>,
    post_size: [u32; 2],
    has_dof: bool,
    has_motion_blur: bool,
    upscaled: bool,
    read_light: bool,
) -> PostRouting {
    let runs_bloom = bloom::blooms(data.bloom, post_size);
    let lensed = data.lens.shows();
    // The tonemapping blends a bloom in where it reads the colors the bloom would write: no pass
    // between them reads those colors.
    let late = runs_bloom && !lensed && !upscaled && !view_blur::blurs(data.view_blur);
    // The resolve writes apart when what follows writes the resolved colors in place. That's depth
    // of field, or bloom's last pass, unless motion blur wrote colors of its own before it. It
    // does too where the light is read back, because nothing copies out of TAA's images, which are
    // storage images.
    let taa_apart = has_dof || (!has_motion_blur && runs_bloom && !late) || read_light;
    PostRouting {
        runs_bloom,
        late,
        taa_apart,
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Mat4, Vec2};

    use super::*;
    use crate::display::OutputLight;
    use crate::{
        Antialiasing, ColorGrading, DisplayOutput, Draws, Lens, ShadowQuality, Tonemapper, Uploads,
        Viewpoint, Viewport,
    };

    const SIZE: [u32; 2] = [64, 64];

    fn graded() -> ColorGrading {
        ColorGrading {
            temperature: 0.35,
            contrast: 1.15,
            saturation: 1.25,
            ..ColorGrading::IDENTITY
        }
    }

    fn frame<'a>(uploads: &'a mut Uploads, draws: &'a Draws, canvas: &'a Draws) -> RenderData<'a> {
        RenderData {
            clear_color: [0.0; 4],
            tonemapper: Tonemapper::PbrNeutral,
            display: DisplayOutput::default(),
            antialiasing: Antialiasing::Taa,
            render_scale: 1.0,
            frame_time: None,
            exposure: 1.0,
            emission_luminance: None,
            auto_exposure: None,
            from_viewport: false,
            time: 0.0,
            lights: &[],
            sky: None,
            atmosphere: None,
            bloom: 0.0,
            color_grading: graded(),
            ambient_occlusion: None,
            bounce_light: None,
            fog: None,
            reflections: None,
            depth_of_field: None,
            motion_blur: None,
            shadow_quality: ShadowQuality::default(),
            lens: Lens::NONE,
            view_blur: 0.0,
            viewport: Viewport {
                origin: [0, 0],
                size: SIZE,
            },
            viewpoint: Viewpoint::default(),
            origin: DVec3::ZERO,
            cut: false,
            jumped: false,
            uploads,
            draws,
            canvas,
            picks: &[],
            read_picks: false,
            outline: None,
            read_view: false,
            list_images: false,
            pixels: None,
            view_mode: None,
        }
    }

    fn viewing<'a>(
        tables: &'a Option<atmosphere::Plan>,
        plan: &'a Option<sky::Plan>,
    ) -> Viewing<'a> {
        Viewing {
            size: SIZE,
            most: SIZE,
            view_size: SIZE,
            post_size: SIZE,
            upscaled: false,
            ids_read: false,
            picks_read: false,
            outlines: None,
            number: 1,
            unjittered: Mat4::IDENTITY,
            lod: crate::mesh::LodView::default(),
            view_projection: Mat4::IDENTITY,
            jitter: Vec2::ZERO,
            antialiased: true,
            smaa: false,
            image_shown: None,
            path_traced: None,
            uses_queries: false,
            raster_skipped: false,
            ids_only: false,
            emitter_room: 1,
            baking: 0,
            read_light: false,
            atmosphere: None,
            fog_sun: None,
            image_sun: false,
            sky: None,
            tables,
            plan,
            held: None,
            fogged: false,
            fog_volume: None,
            fog_first: 0,
            bounce: None,
            occlusion_found: ao::Found::default(),
            visibility_buffer: false,
            glassy: false,
            bends: false,
            rough_glass: false,
            splits: false,
            occluded: None,
            occluded_against: None,
            occlusion_size: SIZE,
            reflected: None,
            traced: None,
            lobes: None,
            rt_reflections: false,
            resolved: 0,
            taa_fresh: false,
            dof_coc: false,
            dof_coc_fresh: false,
            dof_coc_first: 0,
            reflections_first: 0,
            occlusion_first: 0,
            near: None,
            near_first: 0,
            light: OutputLight::SDR,
            sdr_kept: false,
            hdr_kept: false,
        }
    }

    /// Grading alone doesn't run bloom or split TAA; bloom blends late under TAA unless a pass
    /// after bloom reads the view's colors.
    #[test]
    fn color_grading_does_not_force_bloom_or_separate_taa_output() {
        let (mut uploads, draws, canvas) = (Uploads::default(), Draws::default(), Draws::default());
        let data = frame(&mut uploads, &draws, &canvas);

        // 1. Graded without bloom under TAA: no bloom pass, no separate TAA output.
        let unbloomed = post_routing(&data, SIZE, false, false, false, false);
        assert_eq!(
            unbloomed,
            PostRouting {
                runs_bloom: false,
                late: false,
                taa_apart: false,
            }
        );

        // 2. Graded with bloom under TAA (no lens/upscale/view_blur): bloom blends late in
        // tonemapping and TAA writes in place.
        let bloomed_data = RenderData {
            bloom: 0.25,
            ..data
        };
        let bloomed = post_routing(&bloomed_data, SIZE, false, false, false, false);
        assert_eq!(
            bloomed,
            PostRouting {
                runs_bloom: true,
                late: true,
                taa_apart: false,
            }
        );
        let graph_with_colors = || {
            let mut graph = Graph::default();
            let colors = graph.hdr("view colors", SIZE);
            graph.render(label!("view")).clear(colors, [0.0; 4]).add();
            (graph, colors)
        };
        let (mut graph, colors) = graph_with_colors();
        let late_plan = BloomPass::plan(&mut graph, colors, SIZE, bloomed_data.bloom, bloomed.late);
        assert!(late_plan.late().is_some());

        // 3. Graded with lens + bloom under TAA: composite pass runs and TAA writes apart.
        let lensed_data = RenderData {
            lens: Lens {
                vignette: 0.5,
                ..Lens::NONE
            },
            ..bloomed_data
        };
        let lensed = post_routing(&lensed_data, SIZE, false, false, false, false);
        assert_eq!(
            lensed,
            PostRouting {
                runs_bloom: true,
                late: false,
                taa_apart: true,
            }
        );
        let (mut graph, colors) = graph_with_colors();
        let early_plan = BloomPass::plan(&mut graph, colors, SIZE, lensed_data.bloom, lensed.late);
        assert!(early_plan.late().is_none());
    }

    /// View modes showing an image or traced paths skip grading; the view's own colors and kept
    /// blurred views grade iff color grading isn't the identity.
    #[test]
    fn plan_finish_and_plan_kept_gate_grading_by_view_source() {
        let (mut uploads, draws, canvas) = (Uploads::default(), Draws::default(), Draws::default());
        let (tables, plan) = (None, None);
        let base_viewing = viewing(&tables, &plan);

        let finish_for = |data: &RenderData<'_>, viewing: &Viewing<'_>| {
            let mut graph = Graph::default();
            let colors = graph.hdr("view colors", SIZE);
            graph.render(label!("view")).clear(colors, [0.0; 4]).add();
            let mut missing = None;
            let showing = Showing {
                colors: Some(colors),
                blurred: false,
                canvas: None,
                bloom: None,
                ids: None,
                maps: [None; MAPS],
                probes: None,
            };
            plan_finish(
                &mut graph,
                &mut missing,
                showing,
                (None, None),
                data,
                viewing,
            )
        };

        // Normal graded view grades; identity doesn't.
        assert!(finish_for(&frame(&mut uploads, &draws, &canvas), &base_viewing).grades);
        let ungraded = RenderData {
            color_grading: ColorGrading::IDENTITY,
            ..frame(&mut uploads, &draws, &canvas)
        };
        assert!(!finish_for(&ungraded, &base_viewing).grades);

        // ViewMode::Image skips grading even when color_grading is non-identity.
        let image_viewing = Viewing {
            image_shown: Some("view colors"),
            ..base_viewing
        };
        assert!(!finish_for(&frame(&mut uploads, &draws, &canvas), &image_viewing).grades);

        // ViewMode::PathTraced skips grading whether tracing is on or off.
        for traces in [true, false] {
            let traced_viewing = Viewing {
                path_traced: Some(traces),
                ..base_viewing
            };
            assert!(!finish_for(&frame(&mut uploads, &draws, &canvas), &traced_viewing).grades);
        }

        // plan_kept grades iff color_grading isn't the identity.
        let kept_grades = |data: &RenderData<'_>| {
            let mut graph = Graph::default();
            let mut missing = None;
            plan_kept(&mut graph, &mut missing, data, &base_viewing, false)
                .finish
                .grades
        };
        assert!(kept_grades(&frame(&mut uploads, &draws, &canvas)));
        let ungraded = RenderData {
            color_grading: ColorGrading::IDENTITY,
            ..frame(&mut uploads, &draws, &canvas)
        };
        assert!(!kept_grades(&ungraded));
    }
}
