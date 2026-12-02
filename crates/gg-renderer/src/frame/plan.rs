//! Plans the game's view's passes into a frame's graph, a stage at a time: what comes before the
//! draws, the draws, the passes after them, and what the view shows.

use gg_core::label;
use gg_gpu::{ComputePass, Graph, ImageId, RenderPass};

use super::{
    Before, Canvas, Drawn, EarlyPasses, Finish, FogPasses, Post, ShadedPasses, ShadowPasses,
    Upscale, ViewPasses, Viewing, show_missing,
};
use crate::ao::AoPass;
use crate::bloom::BloomPass;
use crate::cluster::{ClusterPlan, Lighting};
use crate::depth_of_field::DepthOfFieldPass;
use crate::exposure::ExposurePass;
use crate::fog::FogPass;
use crate::lens::LensPass;
use crate::mesh::{CullPlan, MeshPass};
use crate::motion_blur::MotionBlurPass;
use crate::particles::{ParticlePass, ParticlePlan};
use crate::reflections::ReflectionPass;
use crate::shadow::{CASCADES, Cascades, MAP_SIZE};
use crate::skin::{SkinPlan, Skinning};
use crate::smaa::SmaaPass;
use crate::taa::TaaPass;
use crate::trace::TracePass;
use crate::view::OutlinePass;
use crate::view_mode::ViewModePass;
use crate::{
    FrameImage, MotionBlur, Outline, RenderData, atmosphere, bloom, depth_of_field, lens,
    motion_blur, sky, smaa, taa, view_mode,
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

/// What the view's passes that shade read besides their targets.
#[derive(Clone, Copy)]
struct Reads<'r> {
    skin: Option<&'r SkinPlan>,
    /// The particles' pool, unless the view shows a part of shading, which draws no particles.
    born: Option<&'r ParticlePlan>,
    clusters: Option<&'r ClusterPlan>,
    maps: Option<[ImageId; CASCADES]>,
    tables: Option<&'r atmosphere::Plan>,
    sky: Option<&'r sky::Plan>,
}

impl<'r> Reads<'r> {
    fn new(
        skin: &'r Option<SkinPlan>,
        particles: &'r Option<ParticlePlan>,
        clusters: &'r Option<ClusterPlan>,
        shadows: &Option<ShadowPasses>,
        data: &RenderData<'_>,
        viewing: &Viewing<'r>,
    ) -> Self {
        Self {
            skin: skin.as_ref(),
            born: particles
                .as_ref()
                .filter(|_| !view_mode::shading(data.view_mode)),
            clusters: clusters.as_ref(),
            maps: shadows.as_ref().map(|shadows| shadows.maps),
            tables: viewing.tables.as_ref(),
            sky: viewing.plan.as_ref(),
        }
    }

    /// What the draws light by: the sky's light as its prefiltering frame left it, the
    /// atmosphere's tables, and the shadows.
    fn lit(self) -> impl Iterator<Item = ImageId> + 'r {
        let tables = self.tables.into_iter().flat_map(atmosphere::Plan::sampled);
        (self.sky.into_iter().flat_map(sky::Plan::sampled))
            .chain(tables)
            .chain(self.maps.into_iter().flatten())
    }

    /// `pass`, reading all that shading needs: `kept`'s culled runs, the skinned vertices, the
    /// particles' pool, the lights' clusters, what the draws light by, and `early`'s ambient
    /// occlusion and reflections.
    fn shading<'g>(
        self,
        pass: RenderPass<'g>,
        kept: Option<&CullPlan>,
        early: [Option<ImageId>; 3],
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

/// Plans the game's view's passes into `graph`, as `viewing` says the frame renders the view.
#[expect(
    clippy::too_many_arguments,
    reason = "the renderer's parts it plans by, each borrowed apart"
)]
pub(super) fn plan_view(
    graph: &mut Graph,
    meshes: &MeshPass,
    skinning: &mut Skinning,
    particles: &mut ParticlePass,
    lighting: &Lighting,
    taa: &TaaPass,
    missing: &mut Option<String>,
    images: &mut Vec<FrameImage>,
    data: &RenderData<'_>,
    viewing: &Viewing<'_>,
) -> ViewPasses {
    let mut before = plan_before(graph, meshes, skinning, particles, lighting, data, viewing);
    let drawn = plan_draws(graph, &mut before, data, viewing);
    let Before {
        skin,
        particles,
        clusters,
        shadows,
        ..
    } = &before;
    let reads = Reads::new(skin, particles, clusters, shadows, data, viewing);
    let (post, shown, ids) = plan_post(graph, &drawn, reads, taa, images, data, viewing);
    let canvas = post.canvas.as_ref().map(|canvas| canvas.colors);
    let finish = plan_finish(graph, missing, shown, canvas, ids, data, viewing);
    ViewPasses {
        before,
        drawn,
        post,
        finish,
    }
}

/// Plans what comes before the view's first pass, in order: the skinning and the particles'
/// births, which the drawing passes read; the culling of the view's opaque runs and the cascades'
/// casters; the shadows; then the lights' binning.
///
/// The culling and the binning run on the compute queue where there's one. The binning runs beside
/// the shadows.
fn plan_before(
    graph: &mut Graph,
    meshes: &MeshPass,
    skinning: &mut Skinning,
    particles: &mut ParticlePass,
    lighting: &Lighting,
    data: &RenderData<'_>,
    viewing: &Viewing<'_>,
) -> Before {
    let skin = skinning.plan(graph, data.draws, meshes);
    let particles = particles.plan(graph, data.draws);
    let aspect = data.viewport.aspect();
    // Shadows are cast from the lights as they shine, an image sky's sun among them. Under a risen
    // atmosphere they're cast from the lights before dimming instead. So the atmosphere's sun casts
    // shadows while it's up, however dim, and none once it's set.
    let casters = match &viewing.atmosphere {
        Some(seen) if !seen.set() => data.lights,
        _ => viewing.shining,
    };
    let cascades = Cascades::fit(casters, &data.viewpoint, aspect);
    let cull = (meshes.cull_bounds(data.draws))
        .map(|bounds| CullPlan::new(graph, bounds, cascades.is_some()));
    let shadows = cascades.map(|cascades| {
        let names = [
            "shadow cascade 0",
            "shadow cascade 1",
            "shadow cascade 2",
            "shadow cascade 3",
        ];
        let labels = [
            label!("shadow cascade 0"),
            label!("shadow cascade 1"),
            label!("shadow cascade 2"),
            label!("shadow cascade 3"),
        ];
        let maps = names.map(|name| graph.depth(name, [MAP_SIZE; 2]));
        let passes = std::array::from_fn(|i| {
            let pass = skinned(skin.as_ref(), graph.render(labels[i]).depth(maps[i]));
            culled(cull.as_ref(), pass).add()
        });
        ShadowPasses {
            cascades,
            maps,
            passes,
        }
    });
    let clusters = lighting.plan(graph);
    Before {
        skin,
        particles,
        cull,
        clusters,
        shadows,
    }
}

/// Plans the view's draws: what's opaque, through a visibility buffer or not, the ambient occlusion
/// and reflections it needs drawn first, its fog, and what blends.
fn plan_draws(
    graph: &mut Graph,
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
        occluded,
        occluded_against,
        occlusion_size,
        traced,
        reflections_first,
        occlusion_first,
        ..
    } = *viewing;
    let Before {
        skin,
        particles,
        cull,
        clusters,
        shadows,
    } = before;
    let reads = Reads::new(skin, particles, clusters, shadows, data, viewing);
    let skin = reads.skin;
    let hdr = graph.hdr("view colors", size);
    let ids = graph.ids("view ids", size);
    // Motion is drawn every frame, antialiased or not, like the IDs, so one pipeline draws each
    // shader. ARCHITECTURE.md's Rendering says why.
    let motion = graph.motion("view motion", size);
    let depth = graph.depth("view depth", size);
    // Adds a view pass named `label` that draws over those before it and shades as it draws.
    let shading =
        |graph: &mut Graph, label, kept: Option<&CullPlan>, early: [Option<ImageId>; 3]| {
            let pass = reads.shading(graph.render(label), kept, early);
            pass.keep(hdr).keep(ids).keep(motion).keep(depth).add()
        };
    let visibility = (cull.as_ref())
        .filter(|cull| visibility_buffer && cull.by_meshlets())
        .map(|_| graph.visibility("view visibility", size));
    let early = cull.is_some() && (occluded.is_some() || traced.is_some());
    let by_indices = (cull.as_ref()).is_some_and(CullPlan::by_indices);
    let opaque_depth =
        (early && (visibility.is_none() || by_indices)).then(|| graph.depth("opaque depth", size));
    let forward_depth = opaque_depth.filter(|_| visibility.is_none());
    let first = match (visibility, forward_depth) {
        (Some(visibility), _) => {
            let first = skinned(skin, graph.render(label!("view visibility")));
            let first = culled(cull.as_ref(), first);
            first.visibility(visibility).ids(ids).depth(depth)
        }
        (None, Some(opaque_depth)) => {
            let first = skinned(skin, graph.render(label!("opaque depth")));
            culled(cull.as_ref(), first).depth(opaque_depth)
        }
        (None, None) => {
            let first = reads.shading(graph.render(label!("view")), cull.as_ref(), [None; 3]);
            first
                .clear(hdr, data.clear_color)
                .ids(ids)
                .motion(motion)
                .depth(depth)
        }
    };
    let first = first.add();
    // Where the view culls, its second pass draws over its first. It runs once the depth pyramid
    // is built from the first pass's depth and the culling's second pass has culled against the
    // pyramid. It draws what the culling's second pass kept. Without a visibility buffer, it also
    // draws the runs the culling doesn't cull.
    let second = cull.as_mut().map(|cull| {
        cull.second_pass(graph, forward_depth.unwrap_or(depth), size);
        match (visibility, forward_depth) {
            (Some(visibility), _) => {
                let second = skinned(skin, graph.render(label!("view visibility second")));
                cull.drawn(second)
                    .keep(visibility)
                    .keep(ids)
                    .keep(depth)
                    .add()
            }
            (None, Some(opaque_depth)) => {
                let label = label!("opaque depth second");
                let second = cull.drawn(skinned(skin, graph.render(label)));
                second.keep(opaque_depth).add()
            }
            (None, None) => shading(graph, label!("view second"), Some(&*cull), [None; 3]),
        }
    });
    let cull = cull.as_ref();
    let early = early.then(|| {
        let rest = visibility.zip(opaque_depth).map(|(_, opaque_depth)| {
            let rest = skinned(skin, graph.render(label!("opaque depth")));
            culled(cull, rest).depth(opaque_depth).add()
        });
        let normals =
            (visibility.filter(|_| traced.is_some()).zip(cull)).map(|(visibility, cull)| {
                let normals = graph.normals("view normals", size);
                let find = graph.compute(label!("view normals")).sample(visibility);
                (cull.shaded(find).overwrite(normals).add(), normals)
            });
        let drawn_normals = opaque_depth
            .filter(|_| traced.is_some())
            .map(|opaque_depth| {
                let normals = graph.normals("opaque normals", size);
                let draw = skinned(skin, graph.render(label!("opaque normals")));
                let draw = culled(cull, draw).clear(normals, [0.0; 4]);
                (draw.keep(opaque_depth).add(), normals)
            });
        let back = traced.is_some().then(|| {
            let back = graph.depth("opaque back depth", size);
            let draw = skinned(skin, graph.render(label!("opaque back faces")));
            (culled(cull, draw).depth(back).add(), back)
        });
        let alone = opaque_depth.unwrap_or(depth);
        let depths = [if visibility.is_some() { depth } else { alone }, alone];
        let ao = occluded.map(|_| {
            let against = occluded_against;
            AoPass::plan(
                graph,
                depths,
                size,
                occlusion_size,
                occlusion_first,
                number,
                against,
            )
        });
        // Each depth's, as they pair.
        let found = [normals, drawn_normals].map(|pair| pair.map(|(_, normals)| normals));
        // The back faces are drawn whenever the view traces reflections.
        let reflections = back.map(|(_, back)| {
            ReflectionPass::plan(graph, reflections_first, depths, back, found, size)
        });
        let mut early = EarlyPasses {
            depth: rest,
            normals,
            drawn_normals,
            back,
            ao,
            reflections,
            view: None,
        };
        let sampled = early.sampled();
        early.view = visibility.is_none().then(|| {
            let view = reads.shading(graph.render(label!("view")), cull, sampled);
            let view = view.clear(hdr, data.clear_color).ids(ids).motion(motion);
            view.depth(depth).add()
        });
        early
    });
    let sampled_early = early.as_ref().map_or([None; 3], EarlyPasses::sampled);
    let shaded = visibility.zip(cull).map(|(visibility, cull)| {
        let shade = graph.compute(label!("view shading")).sample(visibility);
        let shade = (reads.lit().chain(sampled_early.into_iter().flatten()))
            .fold(shade, ComputePass::sample);
        let shade = match reads.clusters {
            Some(clusters) => shade.read_buffer(clusters.buffer),
            None => shade,
        };
        let shade = cull.shaded(shade).overwrite(hdr).overwrite(motion).add();
        let rest = shading(graph, label!("view rest"), Some(cull), sampled_early);
        ShadedPasses {
            visibility,
            shade,
            rest,
        }
    });
    let fog = fogged.then(|| {
        let sky_light = plan.iter().flat_map(sky::Plan::sampled);
        FogPasses {
            plan: FogPass::plan(graph, size, depth, hdr, sky_light),
            blended: shading(graph, label!("view blended"), None, [None; 3]),
        }
    });
    Drawn {
        hdr,
        ids,
        motion,
        depth,
        first,
        second,
        shaded,
        early,
        fog,
    }
}

/// Plans the passes after the draws, in [`RenderData`]'s order, and the canvas. Returns them,
/// then the colors and IDs the view shows at its own size.
///
/// What each pass writes into:
///
/// - TAA: one of its images. It also writes the view's colors apart if what follows writes over
///   them in place, because the next frame resolves against what only the resolve wrote. SMAA:
///   colors of its own, with no history.
/// - Depth of field: those colors. Motion blur and the lens: their own, because they read the
///   pixels round each.
/// - Bloom and color grading: the colors the view shows.
/// - The canvas: colors of its own, at the view's own size, which its tonemapping lays over it.
///
/// Reflections keep the colors before all of these, so a reflection holds none of them. Depth of
/// field and motion blur come before bloom, like Unreal orders them.
fn plan_post(
    graph: &mut Graph,
    drawn: &Drawn,
    reads: Reads<'_>,
    taa: &TaaPass,
    images: &mut Vec<FrameImage>,
    data: &RenderData<'_>,
    viewing: &Viewing<'_>,
) -> (Post, ImageId, ImageId) {
    let Viewing {
        size,
        view_size,
        upscaled,
        number,
        antialiased,
        smaa,
        reflected,
        resolved,
        reflections_first,
        ..
    } = *viewing;
    let Drawn {
        hdr,
        ids,
        motion,
        depth,
        ..
    } = *drawn;
    let blooms = bloom::blooms(data.bloom, size);
    let grades = !data.color_grading.is_identity();
    let circle = (data.depth_of_field)
        .and_then(|focus| depth_of_field::Circle::new(focus, &data.viewpoint, size));
    let blur = data.motion_blur.filter(MotionBlur::blurs);
    let lensed = data.lens.shows();
    // Where the antialiasing's images start among the graph's own. A frame showing an image, drawn
    // without antialiasing, doesn't make them, so the image list leaves them out and offers only
    // what a show finds.
    let unlisted_from = data.list_images.then(|| graph.images().count());
    let taa = antialiased.then(|| {
        // The resolve writes apart when what follows writes the resolved colors in place. That's
        // depth of field, or bloom or color grading, unless motion blur wrote colors of its own
        // before them.
        let apart = circle.is_some() || (blur.is_none() && (blooms || grades));
        let drawn = [hdr, depth, motion];
        taa.plan(graph, resolved, number, size, drawn, apart)
    });
    let smaa = smaa.then(|| SmaaPass::plan(graph, hdr, size));
    let unlisted = unlisted_from.map_or(0..0, |from| from..graph.images().count());
    let shown = taa.as_ref().map_or(hdr, taa::Plan::shown);
    let shown = smaa.as_ref().map_or(shown, smaa::Plan::shown);
    // A frame showing something in place of the view's light keeps nothing. The next reflects what
    // the last frame showing that light kept.
    let keep = (reflected)
        .filter(|_| data.view_mode.is_none())
        .map(|_| ReflectionPass::plan_keep(graph, reflections_first, shown, size));
    // The view is metered as resolved, before the camera's passes, bloom and the canvas. The
    // reasons: the canvas's UI isn't lit, blurring keeps about the mean of what it blurs, and a
    // lens's vignette and grain shouldn't move the exposure.
    let from_viewport = data.from_viewport;
    let metered = data.auto_exposure.is_some() && data.view_mode.is_none();
    let exposure = metered.then(|| ExposurePass::plan(graph, shown, size, from_viewport));
    let focus = circle.map(|circle| DepthOfFieldPass::plan(graph, circle, shown, depth, size));
    let blur = blur.map(|blur| MotionBlurPass::plan(graph, blur, [shown, depth, motion], size));
    let shown = blur.as_ref().map_or(shown, motion_blur::Plan::blurred);
    let bloom = (blooms || grades).then(|| BloomPass::plan(graph, shown, size, blooms, grades));
    let lens = lensed.then(|| LensPass::plan(graph, data.lens, shown, size));
    let shown = lens.as_ref().map_or(shown, lens::Plan::lensed);
    // The view is upscaled to its own size, with IDs, motion and depth of its own for the canvas.
    let upscale = upscaled.then(|| {
        let colors = graph.hdr("view upscaled", view_size);
        let ids_upscaled = graph.ids("view ids upscaled", view_size);
        let motion = graph.motion("view motion upscaled", view_size);
        let depth = graph.depth("view depth upscaled", view_size);
        let pass = graph.render(label!("upscale")).sample(shown).sample(ids);
        let pass = pass.clear(colors, data.clear_color).ids(ids_upscaled);
        Upscale {
            pass: pass.motion(motion).depth(depth).add(),
            sampled: [shown, ids],
            colors,
            ids: ids_upscaled,
            motion,
            depth,
        }
    });
    let (shown, ids, motion, depth) = upscale.as_ref().map_or((shown, ids, motion, depth), |up| {
        (up.colors, up.ids, up.motion, up.depth)
    });
    let canvas = (!data.canvas.is_empty()).then(|| {
        let colors = graph.hdr("canvas colors", view_size);
        let canvas = reads.canvas(graph.render(label!("canvas")));
        let canvas = canvas
            .clear(colors, [0.0; 4])
            .keep(ids)
            .keep(motion)
            .keep(depth);
        Canvas {
            pass: canvas.add(),
            colors,
        }
    });
    if data.list_images {
        view_mode::list(images, graph, unlisted);
    }
    let post = Post {
        taa,
        smaa,
        keep,
        exposure,
        focus,
        blur,
        bloom,
        lens,
        upscale,
        canvas,
    };
    (post, shown, ids)
}

/// Plans what the view shows: `shown` with `canvas` over it, or an image the frame makes or paths
/// traced in its place, tonemapped, then outlined from `ids` and read back.
fn plan_finish(
    graph: &mut Graph,
    missing: &mut Option<String>,
    shown: ImageId,
    canvas: Option<ImageId>,
    ids: ImageId,
    data: &RenderData<'_>,
    viewing: &Viewing<'_>,
) -> Finish {
    let Viewing {
        view_size,
        image_shown,
        path_traced,
        plan,
        image_kept,
        ..
    } = *viewing;
    // In place of all that, the view may show an image the frame makes: the last of its name added
    // so far. Or it shows paths traced, sampling the sky's light where the frame prefilters it, or
    // black without ray queries.
    let view_mode = match (image_shown, path_traced) {
        (Some(name), _) => {
            let found = graph.image_named(name);
            show_missing(missing, name, found.is_some());
            Some(ViewModePass::plan(graph, found, view_size))
        }
        (None, Some(false)) => Some(ViewModePass::plan(graph, None, view_size)),
        (None, _) => None,
    };
    let trace = (path_traced == Some(true)).then(|| {
        let sky = plan.iter().flat_map(sky::Plan::sampled);
        TracePass::plan(graph, view_size, sky)
    });
    // What's shown in the view's place shows without the canvas.
    let (shown, canvas, tonemapper) = match (&view_mode, &trace) {
        (Some(plan), _) => (plan.shown(), None, plan.tonemapper(data.tonemapper)),
        (None, Some(plan)) => (plan.shown(), None, data.tonemapper),
        (None, None) => (shown, canvas, data.tonemapper),
    };
    let read_ids = (data.read_picks).then(|| graph.read_ids(label!("read ids"), ids));
    let kept = image_kept.then(|| {
        // Cleared as a graph's own image is first written, though the pass writes every pixel.
        let color = graph.color("view", view_size);
        let tonemap = (graph.render(label!("tonemap")))
            .clear(color, data.clear_color)
            .sample(shown);
        let tonemap = canvas.into_iter().fold(tonemap, RenderPass::sample);
        (color, tonemap.add())
    });
    // The outline draws into the view's image, from the picks' IDs. So the view shows outlined
    // wherever it shows, and as it's read back.
    let color = kept.map(|(color, _)| color);
    let outline = (data.outline.as_ref().is_some_and(Outline::shows))
        .then(|| OutlinePass::plan(graph, color.expect("kept for the outline"), ids, view_size));
    let read_view = (data.read_view)
        .then(|| graph.read_image(label!("read view"), color.expect("kept to be read back")));
    Finish {
        view_mode,
        trace,
        shown,
        canvas,
        tonemapper,
        kept,
        read_ids,
        outline,
        read_view,
    }
}
