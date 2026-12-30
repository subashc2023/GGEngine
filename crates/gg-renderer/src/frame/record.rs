//! Records the game's view's passes into a frame, a stage at a time, as they were planned.

use gg_core::math::{Mat4, Vec3, Vec4, libm};
use gg_core::{Error, Result};
use gg_gpu::{BufferId, CopyRegion, Frame, ImageId, Pass};

use super::{
    Before, CanvasOnlyPasses, EarlyPasses, Finish, FullRaster, IdsRaster, KeptPasses, MovingDraw,
    Opaque, Post, Recorder, ShadowDraw, Shown, ViewPasses, ViewRaster, Viewing, canvas_projection,
};
use crate::atmosphere::AerialData;
use crate::behind::{BehindData, GlassData, SplitData};
use crate::bounce_light::PROBES_FLAG_NEAR;
use crate::bounce_light::{ProbesData, StaticInputs};
use crate::cluster::ClusterData;
use crate::display::OutputLight;
use crate::fog::FogData;
use crate::light::GpuLight;
use crate::mesh::{
    Casting, CullPlan, CullView, FIRST, FrameData, LodView, MeshPass, Motion, Normals, Outlined,
    Part, Runs, Shaded, Uploaded, Way,
};
use crate::particles::{Emitted, ParticleDraws};
use crate::passes::Passes;
use crate::reflections::{ReflectionData, ReflectionPlanesData};
use crate::shadow::{self, CASCADES, MAPS, OUTLINE, ShadowData, TILES};
use crate::skin::SkinPlan;
use crate::sky::{SkyData, SkyLit, Source};
use crate::tonemap::Look;
use crate::upscale;
use crate::view::Alone;
use crate::{
    Channel, DrawCounts, Reflections, RenderData, ViewMode, ao, atmosphere, exposure, fog, near,
    reflections, taa, view_mode,
};

/// What the passes before the view's draws leave its draws.
struct Prepared {
    emitted: Option<Emitted>,
    /// Where the draws' and the canvas's instances were copied.
    uploaded: Uploaded,
    on_canvas: Uploaded,
    /// Whether the frame culled any runs.
    culled: bool,
    /// The frame's data, except what only the view samples.
    shared: FrameData,
    /// `shared`'s address: the casters and the visibility buffer's draws read it.
    partial: u64,
    /// The lights as the binning pass copies them, and how they're binned.
    view_lights: u64,
    /// Its lamps' tiles' address, or 0 for none.
    lamp_faces: u64,
    clusters: ClusterData,
}

/// What a shadow map drawn afresh takes: all that casts, or past the cascades what holds still. A
/// frame where anything may have changed can't tell what moves, and takes it there too.
fn afresh(i: usize) -> Casting {
    if i < CASCADES {
        Casting::All
    } else {
        Casting::Still
    }
}

/// What the view's draws leave the passes after them.
struct Lit {
    counts: DrawCounts,
    /// The address of the frame's data the canvas reads.
    canvas_data: u64,
}

/// Whether the view shows its reflections' rays, or what each found.
fn rays_shown(data: &RenderData<'_>) -> bool {
    matches!(
        data.view_mode,
        Some(ViewMode::Shading(
            Channel::TracedReflection | Channel::ReflectionRays
        ))
    )
}

/// The sky's light the view's pass shades by: as the frame prefilters it, through `sampled`'s
/// indices, or as an earlier frame left it.
fn sky_data(viewing: &Viewing<'_>, sampled: &dyn Fn(ImageId) -> u32) -> Option<SkyLit> {
    match (viewing.plan, viewing.sky) {
        (Some(plan), Some((_, luminance))) => Some(plan.data(sampled, luminance)),
        _ => viewing.held,
    }
}

/// Draws the canvas into `pass`, in the view's own space and pixels.
fn draw_canvas(
    meshes: &MeshPass,
    pass: &mut Pass<'_, '_>,
    data: &RenderData<'_>,
    view_size: [u32; 2],
    canvas_data: u64,
    on_canvas: Uploaded,
) -> Result<DrawCounts> {
    pass.begin_label(c"canvas");
    let canvas = canvas_projection(view_size);
    let on = data.canvas;
    let drawn = meshes.draw(
        pass,
        canvas,
        canvas_data,
        false,
        view_size,
        on,
        on_canvas,
        Runs::All,
        Way::Canvas,
        None,
        None,
    );
    pass.end_label();
    drawn
}

/// What the view's draws leave [`Finish`]'s passes: the frame's data and skinned vertices for paths,
/// and what the particles wrote, if any did, for the outline.
struct FinishInputs<'a> {
    shared: &'a FrameData,
    skin_buffer: Option<BufferId>,
    emitted: Option<Emitted>,
}

/// What recording the game's view reads across its stages.
#[derive(Clone, Copy)]
pub(super) struct ViewInputs<'a, 'd> {
    pub(super) data: &'a RenderData<'d>,
    pub(super) viewing: &'a Viewing<'a>,
    pub(super) exposure: f32,
    pub(super) air: Option<u64>,
    pub(super) occlusion_noise: u32,
    /// [`ao::Seen::before`].
    pub(super) occlusion_before: [u32; 2],
    /// Whether bounce light has at least one light source (sky, lights, or emitters) this frame.
    pub(super) bounce_lit: bool,
}

impl Recorder<'_> {
    /// Records `view`'s passes into `frame`, as `inputs` says the frame renders the view. Returns
    /// what its unculled draws drew, and whether the frame culled any.
    pub(super) fn record_view(
        mut self,
        frame: &mut Frame<'_>,
        view: ViewPasses,
        inputs: &ViewInputs<'_, '_>,
        grading: u64,
    ) -> Result<(DrawCounts, bool)> {
        let _zone = gg_core::zone!();
        let (skinning, meshes) = (&self.passes.skinning, &mut self.passes.meshes);
        skinning.record(frame, view.skin.as_ref(), inputs.data.draws, meshes)?;
        let skin_buffer = view.skin.as_ref().map(SkinPlan::buffer);
        let (mut counts, culled, shared, emitted) = match &view.raster {
            ViewRaster::None => {
                let shared = self.traced_frame_data(frame, inputs.data, inputs.exposure)?;
                (DrawCounts::default(), false, shared, None)
            }
            ViewRaster::IdsOnly(ids) => {
                let shared = self.traced_frame_data(frame, inputs.data, inputs.exposure)?;
                let (counts, culled) = self.record_ids_only(frame, ids, inputs)?;
                (counts, culled, shared, None)
            }
            ViewRaster::Full(full) => {
                let prepared = self.record_before(frame, &full.before, inputs, skin_buffer)?;
                // Facing the view, along its right and its up.
                let facing = inputs.data.viewpoint.rotation;
                let (right, up) = (facing * Vec3::X, facing * Vec3::Y);
                let born = (prepared
                    .emitted
                    .filter(|_| !view_mode::shading(inputs.data.view_mode)))
                .map(|emitted| self.passes.particles.draws(emitted, right, up));
                let lit = self.record_draws(frame, full, inputs, &prepared, born.as_ref())?;
                let mut counts = lit.counts;
                counts += self.record_post(frame, &full.post, inputs, &prepared, &lit)?;
                let emitted = prepared.emitted;
                (counts, prepared.culled, prepared.shared, emitted)
            }
        };
        counts += self.record_finish(
            frame,
            &view.finish,
            inputs.data,
            inputs.viewing,
            FinishInputs {
                shared: &shared,
                skin_buffer,
                emitted,
            },
            grading,
        )?;
        Ok((counts, culled))
    }

    /// Uploads the frame's lights and returns the base [`FrameData`] for a path-traced view.
    fn traced_frame_data(
        &self,
        frame: &mut Frame<'_>,
        data: &RenderData<'_>,
        exposure: f32,
    ) -> Result<FrameData> {
        let gpu_lights = self.passes.lighting.lights();
        let lights = if gpu_lights.is_empty() {
            0
        } else {
            frame.upload(bytemuck::cast_slice(gpu_lights))?.address()
        };
        Ok(self.frame_data(data, exposure, lights, gpu_lights.len() as u32))
    }

    /// Records the minimal raster passes that populate IDs at the view's own size while paths
    /// traced show in its place.
    fn record_ids_only(
        &mut self,
        frame: &mut Frame<'_>,
        ids: &IdsRaster,
        inputs: &ViewInputs<'_, '_>,
    ) -> Result<(DrawCounts, bool)> {
        let ViewInputs {
            data,
            viewing,
            exposure,
            ..
        } = *inputs;
        let uploaded = self.passes.meshes.upload_draws(frame, data.draws)?;
        let on_canvas = if ids.canvas.is_some() {
            self.passes.meshes.upload_draws(frame, data.canvas)?
        } else {
            Uploaded::default()
        };
        let size = viewing.view_size;
        let culled = match &ids.cull {
            Some(plan) => {
                let seen = CullView {
                    clip_from_world: viewing.view_projection,
                    size,
                    clamped: false,
                    casters: [Vec4::W; OUTLINE],
                    least: 0.0,
                    tiles: None,
                    casting: Casting::All,
                };
                (self.passes.meshes).cull(frame, plan, data.draws, uploaded, seen, &[])?
            }
            None => false,
        };
        // Unlit frame data: only IDs and depth matter, so skip lights, sky, shadows and effects.
        let ids_frame = self.frame_data(data, exposure, 0, 0);
        let ids_data = frame.upload(bytemuck::bytes_of(&ids_frame))?.address();
        let meshes = &self.passes.meshes;
        let (at, draws) = (viewing.view_projection, data.draws);
        let way = Way::Shaded {
            beside_visibility: false,
            depth_prepassed: false,
            part: Part::Whole,
        };
        let mut pass = (frame.render(ids.first)).expect("the graph's own images are always there");
        let first = runs(ids.cull.as_ref(), FIRST);
        let mut counts = meshes.draw(
            &mut pass, at, ids_data, false, size, draws, uploaded, first, way, None, None,
        )?;
        drop(pass);
        if let (Some(plan), Some(second)) = (&ids.cull, ids.second) {
            meshes.cull_second(frame, plan)?;
            let mut pass = (frame.render(second)).expect("the graph's own images are always there");
            let rest = Runs::CulledThenRest(plan, plan.second());
            counts += meshes.draw(
                &mut pass, at, ids_data, false, size, draws, uploaded, rest, way, None, None,
            )?;
        }
        if let Some(canvas) = &ids.canvas {
            let mut pass =
                (frame.render(canvas.pass)).expect("the graph's own images are always there");
            counts += draw_canvas(meshes, &mut pass, data, size, ids_data, on_canvas)?;
        }
        Ok((counts, culled))
    }

    /// Records the passes of a `kept` view into `frame`: its canvas, and what the view shows.
    /// Returns what the canvas drew.
    ///
    /// The canvas has no lit draws, so its data has no lights.
    pub(super) fn record_kept(
        mut self,
        frame: &mut Frame<'_>,
        kept: KeptPasses,
        data: &RenderData<'_>,
        viewing: &Viewing<'_>,
        exposure: f32,
        grading: u64,
    ) -> Result<DrawCounts> {
        let shared = self.frame_data(data, exposure, 0, 0);
        let mut counts = DrawCounts::default();
        if let Some(canvas) = &kept.canvas {
            let on_canvas = self.passes.meshes.upload_draws(frame, data.canvas)?;
            let canvas_data = frame.upload(bytemuck::bytes_of(&shared))?.address();
            let mut pass =
                (frame.render(canvas.pass)).expect("the graph's own images are always there");
            let (meshes, size) = (&self.passes.meshes, viewing.view_size);
            counts += draw_canvas(meshes, &mut pass, data, size, canvas_data, on_canvas)?;
        }
        counts += self.record_finish(
            frame,
            &kept.finish,
            data,
            viewing,
            FinishInputs {
                shared: &shared,
                skin_buffer: None,
                emitted: None,
            },
            grading,
        )?;
        Ok(counts)
    }

    /// Records a `ViewPlan::CanvasOnly` fallback frame into `frame`: draws the canvas over black,
    /// tonemaps kept SDR/HDR view images if requested, and queues any view readback.
    pub(super) fn record_canvas_only(
        self,
        frame: &mut Frame<'_>,
        canvas_only: &CanvasOnlyPasses,
        data: &RenderData<'_>,
        view_size: [u32; 2],
        light: OutputLight,
    ) -> Result<(DrawCounts, Shown)> {
        let _zone = gg_core::zone!("record canvas only");
        let on_canvas = self.passes.meshes.upload_draws(frame, data.canvas)?;
        let mut shared = self.frame_data(data, 1.0, 0, 0);
        shared.alpha = data.canvas.kept_alpha();
        let canvas_data = frame.upload(bytemuck::bytes_of(&shared))?.address();
        let mut pass = (frame.render(canvas_only.canvas.pass))
            .expect("the graph's own images are always there");
        let counts = draw_canvas(
            &self.passes.meshes,
            &mut pass,
            data,
            view_size,
            canvas_data,
            on_canvas,
        )?;
        drop(pass);
        if data.read_picks {
            self.picks.take(frame.number(), None);
        }
        let kept = [
            (canvas_only.sdr, OutputLight::SDR),
            (canvas_only.hdr, light.held()),
        ];
        for (kept, out_light) in kept {
            let Some((_, tonemap)) = kept else {
                continue;
            };
            let mut pass =
                (frame.render(tonemap)).expect("the graph's own images are always there");
            (self.passes.tonemap).draw(
                &mut pass,
                None,
                canvas_only.sources(),
                canvas_only.look,
                out_light,
            );
        }
        if let Some(read) = canvas_only.read_view {
            self.view_read.record(frame, read)?;
        }
        Ok((counts, canvas_only.shown()))
    }

    /// The frame's data, except what only the view samples: `count` lights at address `lights`.
    fn frame_data(
        &self,
        data: &RenderData<'_>,
        exposure: f32,
        lights: u64,
        count: u32,
    ) -> FrameData {
        FrameData {
            camera: data.viewpoint.position.as_vec3(),
            time: data.time,
            exposure,
            light_count: count,
            lights,
            materials: self.passes.meshes.materials_address(),
            eye: data.viewpoint.eye(),
            sky: SkyData::default(),
            shadows: ShadowData::default(),
            clusters: ClusterData::default(),
            ambient_occlusion: 0,
            view_mode: match data.view_mode {
                Some(ViewMode::Shading(channel)) => channel.index(),
                _ => 0,
            },
            fog: FogData::default(),
            aerial: AerialData::default(),
            reflections: ReflectionData::default(),
            mip_bias: 0.0,
            alpha: data.draws.kept_alpha(),
            sky_noise: 0,
            shadow_places: [Vec4::ZERO; MAPS],
            coat: self.passes.meshes.coat_address(),
            radiance: 0,
            radiance_size: 0,
            behind: BehindData::default(),
            split: SplitData::default(),
            probes: ProbesData::default(),
            reflection_planes: ReflectionPlanesData::default(),
            sky_turn: [1.0, 0.0],
            camera_moved: 0,
            filter_tiles: 0,
            lamps: 0,
            lamp_maps: [0; 2],
            lamp_size: 0.0,
            lamp_pixel: 0.0,
            glass: GlassData::default(),
            drawn_scale: 1.0,
            emission_exposure: data.emission_exposure(),
            emission_shown: exposure / data.emission_exposure(),
            sky_shares: 0,
        }
    }

    /// Bears the particles, copies every pass's instances, culls them for the view, the cascades
    /// and the fog's cover, draws the casters and the cover, and bins the lights.
    fn record_before(
        &mut self,
        frame: &mut Frame<'_>,
        before: &Before,
        inputs: &ViewInputs<'_, '_>,
        skin_buffer: Option<BufferId>,
    ) -> Result<Prepared> {
        let ViewInputs {
            data,
            viewing,
            exposure,
            ..
        } = *inputs;
        let emitted = (before.particles.as_ref())
            .map(|plan| self.passes.particles.record(frame, plan, data.draws))
            .transpose()?;
        // Every pass's instances, copied once, culled for the view and the cascades.
        let uploaded = self.passes.meshes.upload_draws(frame, data.draws)?;
        let on_canvas = self.passes.meshes.upload_draws(frame, data.canvas)?;
        let cover = before.cover.map(|(pass, _)| {
            let fitted = viewing.fog_volume.and_then(|volumed| volumed.cover());
            (pass, fitted.expect("a frame plans the cover it fits"))
        });
        let culled = match &before.cull {
            Some(plan) => {
                let seen = CullView {
                    clip_from_world: viewing.view_projection,
                    size: viewing.size,
                    clamped: false,
                    casters: [Vec4::W; OUTLINE],
                    least: 0.0,
                    tiles: None,
                    casting: Casting::All,
                };
                // The cascades' views, as the frame's plan counted them: of the still maps it
                // draws, nearest first, then of what moves over the moving maps, then of the
                // glass that casts in them all. Then the fog's cover's.
                let mut cascades = [seen; MAPS + CASCADES + 2];
                let mut count = 0;
                if let Some(shadows) = &before.shadows {
                    let fitted = &shadows.cascades;
                    let mut view = |i, casters, tiles, casting| {
                        cascades[count] = CullView {
                            clip_from_world: fitted.clip_from_world(i),
                            size: fitted.map_size(),
                            clamped: true,
                            casters,
                            least: fitted.least(i),
                            tiles,
                            casting,
                        };
                        count += 1;
                    };
                    for (i, draw) in shadows.draws.iter().enumerate() {
                        // A map drawn afresh takes all that casts inside the view's outline. A
                        // kept one takes what holds still over the tiles drawn. Past the cascades,
                        // what moves casts nothing.
                        match *draw {
                            ShadowDraw::Held => {}
                            ShadowDraw::Map { tiles: None, .. } => {
                                view(i, fitted.casters(i), None, afresh(i));
                            }
                            ShadowDraw::Map {
                                tiles: Some(tiles), ..
                            }
                            | ShadowDraw::Part { tiles, .. } => {
                                let tiles = Some((tiles, fitted.origin(i)));
                                view(i, [Vec4::W; OUTLINE], tiles, Casting::Still);
                            }
                        }
                    }
                    for (i, moving) in shadows.moving.iter().enumerate() {
                        if let Some(MovingDraw { drawn, .. }) = *moving
                            && drawn != [0; TILES]
                        {
                            let tiles = Some((drawn, fitted.origin(i)));
                            view(i, [Vec4::W; OUTLINE], tiles, Casting::Moving);
                        }
                    }
                    // All the glass the cascades' boxes take, at the nearest's texels, within the
                    // view's outline as the farthest grows it.
                    if shadows.passing.is_some() {
                        let (clip_from_world, size) = fitted.passing_box();
                        cascades[count] = CullView {
                            clip_from_world,
                            size,
                            clamped: true,
                            casters: fitted.casters(CASCADES - 1),
                            least: 0.0,
                            tiles: None,
                            casting: Casting::Passing,
                        };
                        count += 1;
                    }
                }
                // Like a cascade's map drawn afresh: all that casts in its box.
                if let Some((_, cover)) = cover {
                    cascades[count] = CullView {
                        clip_from_world: cover.clip_from_world(),
                        size: cover.size(),
                        clamped: true,
                        casters: [Vec4::W; OUTLINE],
                        least: 0.0,
                        tiles: None,
                        casting: Casting::All,
                    };
                    count += 1;
                }
                let cascades = &cascades[..count];
                (self.passes.meshes).cull(frame, plan, data.draws, uploaded, seen, cascades)?
            }
            None => false,
        };
        let gpu_lights = self.passes.lighting.lights();
        let lights = if gpu_lights.is_empty() {
            0
        } else {
            frame.upload(bytemuck::cast_slice(gpu_lights))?.address()
        };
        let shared = FrameData {
            mip_bias: libm::log2f(upscale::texture_scale(
                viewing.size,
                viewing.view_size,
                viewing.antialiased,
            )),
            drawn_scale: upscale::mip_scale(viewing.size, viewing.view_size),
            ..self.frame_data(data, exposure, lights, gpu_lights.len() as u32)
        };
        // The part of the frame's data that the casters, the visibility buffer's draws and the
        // passes that find normals read: all except what only the view samples.
        let rays_shown = rays_shown(data);
        let partial = FrameData {
            reflections: (viewing.traced)
                .map(|(settings, _)| {
                    ReflectionData::marking(&settings, rays_shown, viewing.lobes.is_some())
                })
                .unwrap_or_default(),
            ..shared
        };
        // The maps and the cover have their own pixels, whatever the view's are.
        let unbiased = FrameData {
            mip_bias: 0.0,
            ..partial
        };
        let biased = partial.mip_bias != 0.0;
        let partial = frame.upload(bytemuck::bytes_of(&partial))?.address();
        let casting =
            if biased && (before.shadows.is_some() || before.lamps.is_some() || cover.is_some()) {
                frame.upload(bytemuck::bytes_of(&unbiased))?.address()
            } else {
                partial
            };
        // Builds or refits the traced scene once before any before-view ray-tracing pass runs.
        if let Some(traced_plan) = &before.traced {
            let traced = (self.passes.traced.as_mut()).expect("made as the frame decided it");
            traced.record(
                frame,
                traced_plan,
                &self.passes.meshes,
                skin_buffer,
                self.passes.meshes.coat_address(),
                partial,
            )?;
        }
        // Bounce light's probes, before the view's draws: its rays share this frame's uploaded
        // light array.
        if let Some(plan) = &before.bounce {
            let traced_data = |lights_addr: u64, sampled: &dyn Fn(ImageId) -> u32| {
                let lit = sky_data(viewing, sampled);
                let [radiance, radiance_size] = lit.map_or([0; 2], |sky| sky.radiance);
                FrameData {
                    lights: lights_addr,
                    sky: lit.map(|sky| sky.data).unwrap_or_default(),
                    radiance,
                    radiance_size,
                    probes: plan.data(sampled),
                    sky_turn: lit.map_or([1.0, 0.0], |sky| sky.turn),
                    ..shared
                }
            };
            let bounce = (self.passes.bounce_light.as_mut()).expect("made as the frame decided it");
            let traced = (self.passes.traced.as_ref()).expect("made as the frame decided it");
            let static_inputs = StaticInputs {
                draws: data.draws,
                lights: self.passes.lighting.lights(),
                sky: viewing.sky,
                sky_prefiltered: viewing.plan.is_some(),
                atmosphere: data.atmosphere,
            };
            bounce.record_before(
                frame,
                plan,
                traced,
                &self.passes.meshes,
                lights,
                data.emission_exposure(),
                static_inputs,
                traced_data,
            )?;
        }
        // The casters, each cascade's from the light. Direct draws floor their LOD against the
        // game's view to match `choose` in `shaders/cull.slang`.
        let main_lod = LodView::new(&viewing.view_projection, viewing.size);
        if let Some(shadows) = &before.shadows {
            let map = shadows.cascades.map_size();
            let draws = data.draws;
            // The culling's slots of the cascades' views follow the view's first, in order.
            let mut slot = FIRST;
            for (i, &draw) in shadows.draws.iter().enumerate() {
                let (pass, copied, cast) = match draw {
                    ShadowDraw::Held => continue,
                    ShadowDraw::Map { pass, tiles: None } => (pass, None, afresh(i)),
                    ShadowDraw::Map { pass, .. } => (pass, None, Casting::Still),
                    ShadowDraw::Part { pass, copy, tiles } => {
                        (pass, Some((copy, tiles)), Casting::Still)
                    }
                };
                slot += 1;
                let mut pass = (frame.render(pass))
                    .expect("the graph's own images and the kept maps are always there");
                let clip = shadows.cascades.clip_from_world(i);
                let cascade = runs(before.cull.as_ref(), slot);
                let way = Way::Shadows(cast);
                (self.passes.meshes).draw(
                    &mut pass,
                    clip,
                    casting,
                    false,
                    map,
                    draws,
                    uploaded,
                    cascade,
                    way,
                    None,
                    Some(&main_lod),
                )?;
                drop(pass);
                if let Some((copy, tiles)) = copied {
                    let regions = &mut self.passes.shadow_copies;
                    regions.clear();
                    shadow::copies(&tiles, shadows.cascades.origin(i), map[0], |copy| {
                        let shadow::Copy { from, to, size } = copy;
                        regions.push(CopyRegion { from, to, size });
                    });
                    frame.copy_depth(copy, regions);
                }
            }
            // Each moving map takes its still map's tiles, in their place, then what moves over
            // them.
            for (i, moving) in shadows.moving.iter().enumerate() {
                let Some(moving) = moving else {
                    continue;
                };
                if let Some(copy) = moving.copy {
                    let regions = &mut self.passes.shadow_copies;
                    regions.clear();
                    shadow::rects(&moving.copied, map[0], |first, size| {
                        let (from, to) = (first, first);
                        regions.push(CopyRegion { from, to, size });
                    });
                    frame.copy_depth(copy, regions);
                }
                if moving.drawn == [0; TILES] {
                    continue;
                }
                slot += 1;
                for (pass, piece) in moving.passes.into_iter().flatten() {
                    let mut pass = (frame.render(pass)).expect("the kept maps are always there");
                    // Drawn from where the stretch places the box's first texel, which is before
                    // the map's first for the part of the box that comes round.
                    let [across, down] = piece.origin.map(|at| 2.0 * at as f32 / map[0] as f32);
                    let placed = Mat4::from_translation(Vec3::new(across, down, 0.0));
                    let clip = placed * shadows.cascades.clip_from_world(i);
                    let cascade = runs(before.cull.as_ref(), slot);
                    let way = Way::Shadows(Casting::Moving);
                    (self.passes.meshes).draw(
                        &mut pass,
                        clip,
                        casting,
                        false,
                        map,
                        draws,
                        uploaded,
                        cascade,
                        way,
                        None,
                        Some(&main_lod),
                    )?;
                }
            }
            // What glass lets through, into each cascade's map of it, from the glass's view: its
            // shader reads the shadows as the view does, to test against the map the view reads.
            if let Some(passing) = &shadows.passing {
                slot += 1;
                let glass = runs(before.cull.as_ref(), slot);
                let size = shadows.cascades.passing_size();
                for (i, &(pass, _)) in passing.iter().enumerate() {
                    let mut pass =
                        (frame.render(pass)).expect("the graph's own images are always there");
                    let sampled = |image| pass.sampled(image);
                    let passing_data = FrameData {
                        shadows: shadows.cascades.data(shadows.sampled(&sampled), None),
                        shadow_places: shadows.cascades.places(),
                        ..unbiased
                    };
                    let address = pass.upload(bytemuck::bytes_of(&passing_data))?.address();
                    let clip = shadows.cascades.passing_clip(i);
                    let way = Way::Passing(i as u32);
                    (self.passes.meshes).draw(
                        &mut pass,
                        clip,
                        address,
                        false,
                        size,
                        draws,
                        uploaded,
                        glass,
                        way,
                        None,
                        Some(&main_lod),
                    )?;
                }
            }
        }
        // What covers the fog, from above, by the culling's last view before the second pass's.
        if let Some((pass, cover)) = cover {
            let mut pass = (frame.render(pass)).expect("the graph's own images are always there");
            let cull = before.cull.as_ref();
            let kept = runs(cull, cull.map_or(FIRST, |plan| plan.second() - 1));
            let (clip, size) = (cover.clip_from_world(), cover.size());
            let way = Way::Shadows(Casting::All);
            (self.passes.meshes).draw(
                &mut pass,
                clip,
                casting,
                false,
                size,
                data.draws,
                uploaded,
                kept,
                way,
                None,
                Some(&main_lod),
            )?;
        }
        // The lamps' tiles.
        if let Some(lamps) = &before.lamps {
            let casters = self.passes.meshes.lamp_casters.upload(frame)?;
            let (meshes, work) = (&self.passes.meshes, &self.passes.lamp_work);
            if let Some((pass, copy)) = lamps.still {
                let mut pass = (frame.render(pass)).expect("the graph's own images are there");
                meshes.draw_lamp_casters(&mut pass, casting, casters, &work.still, false);
                drop(pass);
                frame.copy_depth(copy, &work.tiles);
            }
            if let Some((copy, pass)) = lamps.moving {
                frame.copy_depth(copy, &work.copies);
                let mut pass = (frame.render(pass)).expect("the kept maps are always there");
                meshes.draw_lamp_casters(&mut pass, casting, casters, &work.moving, true);
            }
        }
        let aspect = data.viewport.aspect();
        let (binning, viewpoint) = (before.clusters.as_ref(), &data.viewpoint);
        let faces = self.passes.lamp_work.faces.as_slice();
        let lamp_faces = if before.lamps.is_some() && !faces.is_empty() {
            frame.upload(bytemuck::cast_slice(faces))?.address()
        } else {
            0
        };
        let (view_lights, clusters) =
            (self.passes.lighting).bin(frame, binning, lights, viewpoint, aspect);
        Ok(Prepared {
            emitted,
            uploaded,
            on_canvas,
            culled,
            shared,
            partial,
            view_lights,
            lamp_faces,
            clusters,
        })
    }

    /// Records the view's draws: what's opaque, the ambient occlusion and reflections, the sky, the
    /// fog and what blends.
    fn record_draws(
        &self,
        frame: &mut Frame<'_>,
        full: &FullRaster,
        inputs: &ViewInputs<'_, '_>,
        prepared: &Prepared,
        born: Option<&ParticleDraws<'_>>,
    ) -> Result<Lit> {
        let ViewInputs {
            data,
            viewing,
            exposure,
            air,
            occlusion_noise,
            occlusion_before,
            bounce_lit,
        } = *inputs;
        let Viewing {
            size,
            unjittered,
            view_projection,
            jitter,
            atmosphere,
            fog_sun,
            sky,
            tables,
            occluded,
            traced,
            ..
        } = *viewing;
        let Prepared {
            uploaded,
            shared,
            partial,
            view_lights,
            lamp_faces,
            clusters,
            ..
        } = *prepared;
        let biased = shared.mip_bias != 0.0;
        let (before, drawn) = (&full.before, &full.drawn);
        let cull = before.cull.as_ref();
        let meshes = &self.passes.meshes;
        // The ambient occlusion's and reflections' view-to-clip matrix, off by the frame's offset
        // as it's drawn, and the reflections' view-to-world.
        let aspect = data.viewport.aspect();
        let clip_from_view = taa::jitter(jitter) * data.viewpoint.projection_matrix(aspect);
        let world_from_view = Mat4::from_rotation_translation(
            data.viewpoint.rotation,
            data.viewpoint.position.as_vec3(),
        );
        // The view's data. Its shading pass samples the sky's light, the shadows' maps, the
        // ambient occlusion and the reflections through `sampled`'s indices.
        let early = drawn.opaque.early();
        let occlusion = early.and_then(|early| early.sampled()[0]);
        let gathers = early.is_some_and(|early| early.near.is_some());
        let reflections = early.and_then(|early| early.reflections.as_ref());
        let view_data = |sampled: &dyn Fn(ImageId) -> u32| {
            let lit = sky_data(viewing, sampled);
            let shadows = (before.shadows.as_ref()).map(|shadows| {
                let passing = (shadows.passing).map(|passing| passing.map(|(_, map)| sampled(map)));
                shadows.cascades.data(shadows.sampled(sampled), passing)
            });
            let shadow_places = (before.shadows.as_ref())
                .map_or([Vec4::ZERO; MAPS], |shadows| shadows.cascades.places());
            let sky = lit.map(|sky| sky.data.luminance);
            let aerial = atmosphere
                .as_ref()
                .zip(tables.as_ref())
                .map(|(seen, tables)| {
                    let froxels = sampled(tables.aerial());
                    AerialData::new(unjittered, froxels, seen.illuminance())
                });
            let [radiance, radiance_size] = lit.map_or([0; 2], |sky| sky.radiance);
            let shared = FrameData {
                lights: view_lights,
                lamps: lamp_faces,
                lamp_maps: (before.lamps).map_or([0; 2], |lamps| lamps.sampled(sampled)),
                lamp_size: before.lamps.map_or(0.0, |lamps| lamps.size[0] as f32),
                lamp_pixel: before.lamps.map_or(0.0, |lamps| lamps.pixel),
                sky: lit.map(|sky| sky.data).unwrap_or_default(),
                radiance,
                radiance_size,
                sky_noise: if viewing.antialiased {
                    let offsets = taa::offsets_for(viewing.size, viewing.most, viewing.view_size);
                    self.passes.taa.sky_noise(offsets, viewing.unjittered)
                } else {
                    0
                },
                shadows: shadows.unwrap_or_default(),
                shadow_places,
                clusters,
                ambient_occlusion: occlusion.map_or(0, sampled),
                fog: FogData::new(
                    data.fog,
                    sky,
                    fog_sun,
                    exposure,
                    viewing.fog_volume.map(|_| unjittered),
                ),
                aerial: aerial.unwrap_or_default(),
                reflections: (reflections.zip(traced))
                    .map(|(plan, (settings, _))| plan.data(sampled, &settings, rays_shown(data)))
                    .unwrap_or_default(),
                probes: bounce_lit
                    .then_some(before.bounce.as_ref())
                    .flatten()
                    .map(|plan| {
                        let mut probes = plan.data(sampled);
                        if gathers {
                            probes.flags |= PROBES_FLAG_NEAR;
                        }
                        probes
                    })
                    .unwrap_or_default(),
                sky_shares: bounce_lit
                    .then_some(before.bounce.as_ref())
                    .flatten()
                    .map_or(0, |plan| plan.sky_shares(sampled)),
                reflection_planes: reflections
                    .map(|plan| plan.planes_data(sampled, ao::Unprojection::new(clip_from_view)))
                    .unwrap_or_default(),
                sky_turn: lit.map_or([1.0, 0.0], |sky| sky.turn),
                camera_moved: u32::from(
                    viewing.antialiased && self.passes.taa.camera_moved(viewing.unjittered),
                ),
                filter_tiles: u32::from(
                    !viewing.antialiased
                        && data.view_mode.is_none()
                        && matches!(
                            data.viewpoint.projection,
                            crate::Projection::Orthographic { .. }
                        )
                        && data.viewpoint.rotation.xyz() == Vec3::ZERO
                        && shared.light_count == 0
                        && !bounce_lit
                        && lit.is_none(),
                ),
                ..shared
            };
            (shared, lit)
        };
        // What the occlusion reads of the frame: its probes and its sky.
        let probed_data = |sampled: &dyn Fn(ImageId) -> u32| {
            let lit = sky_data(viewing, sampled);
            FrameData {
                sky: lit.map(|sky| sky.data).unwrap_or_default(),
                sky_turn: lit.map_or([1.0, 0.0], |sky| sky.turn),
                probes: (before.bounce.as_ref())
                    .map_or_else(Default::default, |plan| plan.data(sampled)),
                sky_shares: (before.bounce.as_ref()).map_or(0, |plan| plan.sky_shares(sampled)),
                ..shared
            }
        };
        let occlusion_seen = occluded.map(|settings| {
            let cells = (before.bounce.as_ref().filter(|_| bounce_lit))
                .map(|plan| plan.state().corners())
                .unwrap_or_default();
            ao::Seen {
                clip_from_view,
                offset: jitter,
                world_from_view,
                settings,
                cells,
                noise: occlusion_noise,
                before: occlusion_before,
                probed: bounce_lit.then_some(&probed_data as &ao::FrameOf<'_>),
            }
        });
        let (curr_sky_luminance, held_irradiance, curr_has_sky) = match (viewing.plan, viewing.sky)
        {
            (Some(_), Some((_, luminance))) => (Some(luminance), 0, true),
            _ => match viewing.held {
                Some(held) => (Some(held.data.luminance), held.data.irradiance, true),
                None => (None, 0, false),
            },
        };
        // The fog as rays off the view take it, which read no sums, but light the air as the volume
        // does as far as it reaches. Traced rays don't, nor do the screen's beside them, so that
        // both show the same fog.
        let volume = viewing.fog_volume.filter(|_| !viewing.rt_reflections);
        let volume = volume.map(|_| unjittered);
        let fogged = |sky| FogData::new(data.fog, sky, fog_sun, exposure, volume);
        let curr_fog = fogged(curr_sky_luminance);
        let curr_aerial_luminance = atmosphere
            .as_ref()
            .filter(|_| tables.is_some())
            .map_or(0.0, atmosphere::Seen::illuminance);
        let curr_sky_rotation = viewing.sky.map_or(0.0, |(source, _)| source.turn());
        let reflections_seen = traced.map(|(settings, kept)| reflections::Seen {
            clip_from_view,
            world_from_view,
            unjittered,
            offset: jitter,
            camera: data.viewpoint.position.as_vec3(),
            exposure,
            kept,
            kept_scale: kept.map_or(1.0, |kept| exposure::rescale(exposure, kept.exposure)),
            curr_fog,
            curr_aerial_luminance,
            held_irradiance,
            curr_has_sky,
            curr_sky_rotation,
            settings,
            rays: matches!(
                data.view_mode,
                Some(ViewMode::Shading(Channel::ReflectionRays))
            ),
            whole: matches!(
                data.view_mode,
                Some(ViewMode::Shading(
                    Channel::TracedReflection | Channel::ReflectionRays
                ))
            ),
        });
        let rt_frame_data = |sampled: &dyn Fn(ImageId) -> u32| {
            let lit = sky_data(viewing, sampled);
            let shadows = (before.shadows.as_ref()).map(|shadows| {
                let passing = (shadows.passing).map(|passing| passing.map(|(_, map)| sampled(map)));
                shadows.cascades.data(shadows.sampled(sampled), passing)
            });
            let shadow_places = (before.shadows.as_ref())
                .map_or([Vec4::ZERO; MAPS], |shadows| shadows.cascades.places());
            let [radiance, radiance_size] = lit.map_or([0; 2], |sky| sky.radiance);
            let sky_lum = lit.map(|sky| sky.data.luminance);
            let aerial = atmosphere
                .as_ref()
                .zip(tables.as_ref())
                .map(|(seen, tables)| {
                    let froxels = sampled(tables.aerial());
                    AerialData::new(unjittered, froxels, seen.illuminance())
                });
            FrameData {
                lights: view_lights,
                lamps: lamp_faces,
                lamp_maps: (before.lamps).map_or([0; 2], |lamps| lamps.sampled(sampled)),
                lamp_size: before.lamps.map_or(0.0, |lamps| lamps.size[0] as f32),
                lamp_pixel: before.lamps.map_or(0.0, |lamps| lamps.pixel),
                sky: lit.map(|sky| sky.data).unwrap_or_default(),
                radiance,
                radiance_size,
                shadows: shadows.unwrap_or_default(),
                shadow_places,
                clusters,
                fog: fogged(sky_lum),
                aerial: aerial.unwrap_or_default(),
                probes: bounce_lit
                    .then_some(before.bounce.as_ref())
                    .flatten()
                    .map(|plan| plan.data(sampled))
                    .unwrap_or_default(),
                sky_shares: bounce_lit
                    .then_some(before.bounce.as_ref())
                    .flatten()
                    .map_or(0, |plan| plan.sky_shares(sampled)),
                sky_turn: lit.map_or([1.0, 0.0], |sky| sky.turn),
                ..shared
            }
        };
        let near_seen = viewing.near.map(|near| near::Seen {
            clip_from_view,
            world_from_view,
            unjittered,
            most: near.most,
            relit: near.relit,
            gathered: near.gathered,
            scale: exposure::rescale(exposure, near.exposure),
        });
        let rt_record =
            (viewing.rt_reflections || near_seen.is_some()).then(|| reflections::RtRecordInputs {
                traced: self
                    .passes
                    .traced
                    .as_ref()
                    .expect("made when ray-traced reflections are enabled"),
                coat: meshes.coat_address(),
                frame_data: &rt_frame_data,
            });
        let in_air = (self.passes.fog.reflections()).map(|trace| reflections::AirRecordInputs {
            trace,
            frame_data: &rt_frame_data,
        });
        // Records the occlusion and reflections `early` has, as the frame's next passes.
        let (ao_pass, reflection_pass) =
            (self.passes.ao.as_ref(), self.passes.reflections.as_ref());
        let near_pass = self.passes.near.as_ref();
        let record_early = |frame: &mut Frame<'_>, early: &EarlyPasses| {
            if let (Some(plan), Some(seen)) = (&early.ao, &occlusion_seen) {
                ao_pass
                    .expect("AO pass prepared before frame")
                    .record(frame, plan, seen)?;
            }
            if let (Some(plan), Some(seen), Some(scene)) = (&early.near, &near_seen, &rt_record) {
                near_pass
                    .expect("near light's pass prepared before frame")
                    .record(frame, plan, seen, scene)?;
            }
            if let (Some(plan), Some(seen)) = (&early.reflections, &reflections_seen) {
                reflection_pass
                    .expect("reflection pass prepared before frame")
                    .record(frame, plan, seen, in_air.as_ref(), rt_record.as_ref())?;
            }
            Ok::<_, Error>(())
        };
        // Draws only the depth of the culled runs `runs` keeps, for the ambient occlusion and
        // reflections, or the runs' normals, as `way` says.
        let draw_alone = |pass: &mut Pass<'_, '_>, runs: Runs<'_>, way| {
            let (draws, at) = (data.draws, view_projection);
            meshes.draw(
                pass, at, partial, biased, size, draws, uploaded, runs, way, None, None,
            )
        };
        let draw_depth = |pass: &mut Pass<'_, '_>, runs: Runs<'_>, beside_visibility| {
            draw_alone(pass, runs, Way::Depth { beside_visibility })
        };
        // When reflecting, draws in `pass` the culled runs `plan` kept in both view passes. `way`
        // says what's drawn: their normals or their far sides' depth.
        let draw_kept = |frame: &mut Frame<'_>, pass, plan: &CullPlan, way| {
            let mut pass = (frame.render(pass)).expect("the graph's own images are always there");
            for slot in [FIRST, plan.second()] {
                draw_alone(&mut pass, Runs::Culled(plan, slot), way)?;
            }
            Ok::<_, Error>(())
        };
        // Draws the normals and/or motion of the culled runs whose depth only was drawn, where
        // they're nearest, then the far sides. It draws all those runs, or, with
        // `beside_visibility`, those drawn other than into the visibility buffer.
        let draw_early =
            |frame: &mut Frame<'_>, early: &EarlyPasses, plan: &CullPlan, beside_visibility| {
                if let Some((drawn, _)) = early.drawn_normals {
                    draw_kept(frame, drawn, plan, Way::Normals { beside_visibility })?;
                }
                if let Some(drawn) = early.drawn_motion {
                    draw_kept(frame, drawn, plan, Way::Motion { beside_visibility })?;
                }
                if let Some((back, _)) = early.back {
                    draw_kept(frame, back, plan, Way::BackFaces)?;
                }
                Ok::<_, Error>(())
            };
        let mip_scale =
            upscale::texture_scale(viewing.size, viewing.view_size, viewing.antialiased);
        // Draws what's opaque as `Opaque` says, and opens the pass that draws the sky and the runs
        // after: the view's rest, its pass after the occlusion and reflections, or, drawn forward,
        // its first pass.
        let (mut pass, shared, frame_data, lit) = match (&drawn.opaque, cull) {
            (
                &Opaque::Visibility {
                    visibility,
                    first,
                    second,
                    ref early,
                    shade,
                    layers,
                    rest,
                },
                Some(plan),
            ) => {
                let mut pass =
                    (frame.render(first)).expect("the graph's own images are always there");
                let (draws, visible) = (data.draws, Way::Visibility);
                let first = Runs::Culled(plan, FIRST);
                let at = view_projection;
                meshes.draw(
                    &mut pass, at, partial, biased, size, draws, uploaded, first, visible, None,
                    None,
                )?;
                drop(pass);
                meshes.cull_second(frame, plan)?;
                let mut pass =
                    (frame.render(second)).expect("the graph's own images are always there");
                let second = Runs::Culled(plan, plan.second());
                meshes.draw(
                    &mut pass, at, partial, biased, size, draws, uploaded, second, visible, None,
                    None,
                )?;
                drop(pass);
                if let Some(early) = early {
                    if let Some(depth) = early.depth {
                        let mut pass =
                            (frame.render(depth)).expect("the graph's own images are always there");
                        for slot in [FIRST, plan.second()] {
                            draw_depth(&mut pass, Runs::Culled(plan, slot), true)?;
                        }
                    }
                    if let Some((find, normals)) = early.normals {
                        let mut pass = frame.compute(find);
                        let view = Normals {
                            clip_from_world: view_projection,
                            size,
                            mip_scale,
                            visibility,
                            normals,
                            motion: drawn.motion,
                            frame: partial,
                        };
                        meshes.find_normals(&mut pass, plan, &view)?;
                    }
                    if let Some(find) = early.motion {
                        let mut pass = frame.compute(find);
                        let view = Motion {
                            clip_from_world: view_projection,
                            size,
                            visibility,
                            motion: drawn.motion,
                            frame: partial,
                        };
                        meshes.find_motion(&mut pass, plan, &view)?;
                    }
                    draw_early(frame, early, plan, true)?;
                    record_early(frame, early)?;
                }
                let early_motion = early.as_ref().is_some_and(|early| early.early_motion);
                let mut shade = frame.compute(shade);
                let (frame_data, lit) = view_data(&|image| shade.sampled(image));
                let shared = shade.upload(bytemuck::bytes_of(&frame_data))?.address();
                // Each pass's own image indices are the same.
                let seen = Shaded {
                    clip_from_world: view_projection,
                    clear: data.clear_color,
                    size,
                    mip_scale,
                    visibility,
                    colors: drawn.hdr,
                    motion: (!early_motion).then_some(drawn.motion),
                    lit: drawn.lit,
                    frame: shared,
                };
                meshes.shade(&mut shade, plan, &seen, false)?;
                drop(shade);
                if let Some(layers) = layers {
                    meshes.shade(&mut frame.compute(layers), plan, &seen, true)?;
                }
                let pass = (frame.render(rest)).expect("the graph's own images are always there");
                (pass, shared, frame_data, lit)
            }
            (
                &Opaque::DepthFirst {
                    first,
                    second,
                    ref early,
                    view,
                },
                Some(plan),
            ) => {
                let mut pass =
                    (frame.render(first)).expect("the graph's own images are always there");
                draw_depth(&mut pass, Runs::Culled(plan, FIRST), false)?;
                drop(pass);
                meshes.cull_second(frame, plan)?;
                let mut pass =
                    (frame.render(second)).expect("the graph's own images are always there");
                draw_depth(&mut pass, Runs::Culled(plan, plan.second()), false)?;
                drop(pass);
                draw_early(frame, early, plan, false)?;
                record_early(frame, early)?;
                let mut pass =
                    (frame.render(view)).expect("the graph's own images are always there");
                let (frame_data, lit) = view_data(&|image| pass.sampled(image));
                let shared = pass.upload(bytemuck::bytes_of(&frame_data))?.address();
                (pass, shared, frame_data, lit)
            }
            (&Opaque::Forward { first, .. }, _) => {
                let mut pass =
                    (frame.render(first)).expect("the graph's own images are always there");
                let (frame_data, lit) = view_data(&|image| pass.sampled(image));
                let shared = pass.upload(bytemuck::bytes_of(&frame_data))?.address();
                (pass, shared, frame_data, lit)
            }
            (_, None) => {
                unreachable!("only a view that culls has a visibility buffer or early passes")
            }
        };
        // Draws the atmosphere's sky or the image sky behind everything, in place of the clear
        // color, unless the view shows a part of shading.
        let draws_sky = !view_mode::shading(data.view_mode);
        if draws_sky && let (Some(seen), Some(tables), Some(air)) = (&atmosphere, tables, air) {
            let made = self
                .passes
                .atmosphere
                .as_ref()
                .expect("atmosphere pass prepared before frame");
            let drawn = atmosphere::Drawn {
                atmosphere: air,
                transmittance: pass.sampled(tables.transmittance()),
                sky_view: pass.sampled(tables.sky_view()),
                scale: seen.illuminance() * exposure,
                disk: seen.disk(),
            };
            made.draw(&mut pass, &data.viewpoint, aspect, jitter, &drawn);
        } else if draws_sky
            && lit.is_some()
            && let Some((Source::Image { sky, .. }, _)) = sky
        {
            let drawn = self
                .passes
                .sky
                .as_ref()
                .expect("sky pass prepared before frame");
            drawn.draw(&mut pass, &data.viewpoint, aspect, jitter, &sky, exposure);
        }
        // Up to its glass if a pass of its own draws the glass, and the rest after it.
        let beside_visibility = matches!(drawn.opaque, Opaque::Visibility { .. });
        let depth_prepassed = drawn.opaque.early().is_some_and(|early| early.depth_shared);
        let way = Way::Shaded {
            beside_visibility,
            depth_prepassed,
            part: if drawn.glass.is_some() {
                Part::BeforeGlass
            } else {
                Part::Whole
            },
        };
        let runs = |slot| runs(cull, slot);
        // In fog, a view that culls nothing has nothing opaque to draw before the fog except the
        // sky. All it draws blends, or is opaque past the culling's budget and draws over the fog.
        // Soft particles draw apart only where the view culls.
        let mut counts = if drawn.blended.is_some() && cull.is_none() {
            DrawCounts::default()
        } else {
            let (at, draws) = (view_projection, data.draws);
            let first = runs(FIRST);
            meshes.draw(
                &mut pass, at, shared, biased, size, draws, uploaded, first, way, born, None,
            )?
        };
        // Draws what the first pass didn't draw, over the first pass. It draws in its own pass,
        // after the depth pyramid from the first pass's depth and the culling's second pass against
        // the pyramid. With a visibility buffer or after the ambient occlusion, it draws in the
        // same pass, because its culling has run.
        if let Some(plan) = cull {
            if let Opaque::Forward {
                second: Some(second),
                ..
            } = drawn.opaque
            {
                drop(pass);
                meshes.cull_second(frame, plan)?;
                pass = (frame.render(second)).expect("the graph's own images are always there");
            }
            // What blends draws apart under fog or soft particles, in a pass of its own.
            let rest = if drawn.blended.is_some() {
                Runs::Culled(plan, plan.second())
            } else {
                Runs::CulledThenRest(plan, plan.second())
            };
            let (at, draws) = (view_projection, data.draws);
            counts += meshes.draw(
                &mut pass, at, shared, biased, size, draws, uploaded, rest, way, born, None,
            )?;
        }
        drop(pass);
        if let (Some(light), Some(ao)) = (&drawn.light, &self.passes.ao) {
            ao.record_light(frame, light, exposure);
        }
        if let Some(focus) = &drawn.focus {
            let bounce = (self.passes.bounce_light.as_ref()).expect("made as the frame decided it");
            let world_from_clip = viewing.view_projection.inverse();
            let eye = data.viewpoint.position.as_vec3();
            bounce.record_focus(frame, focus, world_from_clip, eye)?;
        }
        // Soft particles' distances are found from what's opaque. In fog, what's opaque is fogged,
        // the sky included. Then what blends draws over it in its own pass, and fogs itself. Where
        // it splits at glass, the nearest glass's depth draws first, and the pass then draws what
        // blends after the scene's place behind that glass, which glass covers.
        if let Some(blended) = &drawn.blended {
            if let Some(distances) = blended.distances {
                let projection = data.viewpoint.projection_matrix(aspect);
                let particles = &self.passes.particles;
                particles.record_distances(frame, distances, drawn.depth, projection, size);
            }
            let fogged = match &drawn.fog {
                Some(fog) => self.passes.fog.record(
                    frame,
                    fog,
                    view_projection,
                    unjittered,
                    &frame_data,
                    shared,
                )?,
                None => shared,
            };
            let rest = match cull {
                Some(plan) => Runs::Rest(plan),
                None => Runs::All,
            };
            let (at, draws) = (view_projection, data.draws);
            if let Some((glass_depth, _)) = blended.glass_depth {
                let mut pass =
                    (frame.render(glass_depth)).expect("the graph's own images are always there");
                let way = Way::GlassDepth;
                meshes.draw(
                    &mut pass, at, shared, biased, size, draws, uploaded, rest, way, None, None,
                )?;
            }
            let mut pass =
                (frame.render(blended.pass)).expect("the graph's own images are always there");
            let fading = (born.copied().zip(blended.distances))
                .map(|(born, (_, distances))| born.fading(pass.sampled(distances)));
            let born = fading.as_ref().or(born);
            counts += meshes.draw(
                &mut pass, at, fogged, biased, size, draws, uploaded, rest, way, born, None,
            )?;
            if let Some((_, glass_depth)) = blended.glass_depth {
                let fog = match drawn.fog.as_ref().and_then(fog::Plan::volume_images) {
                    Some((sums, far_sky)) => frame_data
                        .fog
                        .summed(pass.sampled(sums), pass.sampled(far_sky)),
                    None => frame_data.fog,
                };
                let behind_data = FrameData {
                    fog,
                    split: SplitData::behind(pass.sampled(glass_depth)),
                    ..frame_data
                };
                let behind = pass.upload(bytemuck::bytes_of(&behind_data))?.address();
                let way = Way::Shaded {
                    beside_visibility,
                    depth_prepassed: false,
                    part: Part::BehindGlass,
                };
                counts += meshes.draw(
                    &mut pass, at, behind, biased, size, draws, uploaded, rest, way, born, None,
                )?;
            }
        }
        // Glass draws in a pass of its own, from what its pass drew before it, and the back faces
        // of solids' glass that bends light. What blends after the scene's place draws there too,
        // except what of it splits and is behind the nearest glass.
        if let Some(glass) = &drawn.glass {
            let rest = match cull {
                Some(plan) => Runs::Rest(plan),
                None => Runs::All,
            };
            let (at, draws) = (view_projection, data.draws);
            if let Some(backs) = glass.behind.backs {
                let mut pass =
                    (frame.render(backs.pass)).expect("the graph's own images are always there");
                let way = Way::GlassBacks;
                meshes.draw(
                    &mut pass, at, shared, biased, size, draws, uploaded, rest, way, None, None,
                )?;
                drop(pass);
                let mut pass = (frame.render(backs.beyond_pass))
                    .expect("the graph's own images are always there");
                let beyond_data = FrameData {
                    behind: glass
                        .behind
                        .beyond_data(backs, |image| pass.sampled(image), at),
                    ..frame_data
                };
                let beyond = pass.upload(bytemuck::bytes_of(&beyond_data))?.address();
                let way = Way::GlassBeyond;
                meshes.draw(
                    &mut pass, at, beyond, biased, size, draws, uploaded, rest, way, None, None,
                )?;
            }
            self.passes
                .behind
                .as_ref()
                .expect("behind pass prepared before frame")
                .record(frame, &glass.behind);
            if let (Some(rays), Some(seen), Some(scene)) =
                (&glass.rays, &reflections_seen, &rt_record)
            {
                let mut pass =
                    (frame.render(rays.front)).expect("the graph's own images are always there");
                let way = Way::GlassFront;
                meshes.draw(
                    &mut pass, at, shared, biased, size, draws, uploaded, rest, way, None, None,
                )?;
                drop(pass);
                reflection_pass
                    .expect("reflection pass prepared before frame")
                    .record_glass(frame, rays, seen, scene, frame_data.sky_noise)?;
            }
            let mut pass =
                (frame.render(glass.pass)).expect("the graph's own images are always there");
            let thickness = (data.reflections.filter(Reflections::reflects))
                .map_or(Reflections::default().thickness, |reflections| {
                    reflections.thickness
                });
            let fog = match drawn.fog.as_ref().and_then(fog::Plan::volume_images) {
                Some((sums, far_sky)) => frame_data
                    .fog
                    .summed(pass.sampled(sums), pass.sampled(far_sky)),
                None => frame_data.fog,
            };
            let glass_depth = drawn
                .blended
                .as_ref()
                .and_then(|blended| blended.glass_depth);
            let glass_data = FrameData {
                fog,
                behind: glass
                    .behind
                    .data(|image| pass.sampled(image), at, thickness),
                glass: glass
                    .behind
                    .glass_data(|image| pass.sampled(image), glass.rays),
                split: glass_depth.map_or(SplitData::default(), |(_, image)| {
                    SplitData::in_front(pass.sampled(image))
                }),
                ..frame_data
            };
            let glassed = pass.upload(bytemuck::bytes_of(&glass_data))?.address();
            let distances = drawn.blended.as_ref().and_then(|blended| blended.distances);
            let fading = (born.copied().zip(distances))
                .map(|(born, (_, distances))| born.fading(pass.sampled(distances)));
            let born = fading.as_ref().or(born);
            let way = Way::Shaded {
                beside_visibility,
                depth_prepassed: false,
                part: Part::FromGlass,
            };
            counts += meshes.draw(
                &mut pass, at, glassed, biased, size, draws, uploaded, rest, way, born, None,
            )?;
        }
        // The canvas's data. It has no ambient occlusion, bounce probes, or reflections, because
        // those are in the 3D view's space and depth. It has no fog or haze, because it's in the
        // view's own space. It shows its light whatever the view shows, like the tools' overlays,
        // because it's the game's UI.
        let canvas_data = if frame_data.ambient_occlusion == 0
            && frame_data.probes == ProbesData::default()
            && drawn.fog.is_none()
            && frame_data.aerial == AerialData::default()
            && frame_data.reflections == ReflectionData::default()
            && frame_data.reflection_planes == ReflectionPlanesData::default()
            && frame_data.view_mode == 0
            && frame_data.mip_bias == 0.0
            && frame_data.drawn_scale == 1.0
        {
            shared
        } else {
            let unoccluded = FrameData {
                ambient_occlusion: 0,
                probes: ProbesData::default(),
                fog: FogData::default(),
                aerial: AerialData::default(),
                reflections: ReflectionData::default(),
                reflection_planes: ReflectionPlanesData::default(),
                view_mode: 0,
                mip_bias: 0.0,
                drawn_scale: 1.0,
                ..frame_data
            };
            frame.upload(bytemuck::bytes_of(&unoccluded))?.address()
        };
        Ok(Lit {
            counts,
            canvas_data,
        })
    }

    /// Records the passes after the draws, in [`RenderData`]'s order, then the canvas. Returns
    /// what the canvas drew.
    fn record_post(
        &mut self,
        frame: &mut Frame<'_>,
        post: &Post,
        inputs: &ViewInputs<'_, '_>,
        prepared: &Prepared,
        lit: &Lit,
    ) -> Result<DrawCounts> {
        let ViewInputs {
            data,
            viewing,
            exposure,
            ..
        } = *inputs;
        let mut counts = DrawCounts::default();
        let drawn = taa::Drawn {
            unjittered: viewing.unjittered,
            clip_from_world: viewing.view_projection,
            jitter: viewing.jitter,
            exposure,
        };
        if let Some(plan) = &post.taa {
            self.passes.taa.resolve(frame, plan, drawn)?;
        }
        if let Some(plan) = &post.coc {
            self.passes.depth_of_field.record_coc(frame, plan, drawn)?;
        }
        if let (Some(keep_depth), Some(plan)) = (post.taa_keep_depth, &post.taa) {
            self.passes.taa.record_keep_depth(frame, keep_depth, plan);
        }
        if let Some(plan) = &post.smaa {
            let smaa = self
                .passes
                .smaa
                .as_ref()
                .expect("made by the frame that planned it");
            smaa.record(frame, plan, data.tonemapper, &data.color_grading);
        }
        if let Some(keep) = &post.keep {
            // Without antialiasing's offset, which moves no depth.
            let aspect = data.viewport.aspect();
            let clip_from_view = data.viewpoint.projection_matrix(aspect);
            self.passes
                .reflections
                .as_ref()
                .expect("reflection pass prepared before frame")
                .keep(frame, keep, clip_from_view);
        }
        if let (Some(plan), Some(auto_exposure)) = (&post.exposure, &data.auto_exposure) {
            self.passes
                .exposure
                .as_ref()
                .expect("exposure pass prepared before frame")
                .record(frame, plan, exposure, auto_exposure)?;
        }
        if let Some(plan) = &post.focus {
            self.passes.depth_of_field.record(frame, plan);
        }
        if let Some(plan) = &post.blur {
            let cut = data.cut || data.jumped;
            (self.passes.motion_blur).record(frame, plan, drawn, viewing.number, cut)?;
        }
        if let Some(plan) = &post.bloom {
            self.passes
                .bloom
                .as_ref()
                .expect("bloom pass prepared before frame")
                .record(frame, plan);
        }
        if let Some(plan) = &post.lens {
            self.passes
                .lens
                .as_ref()
                .expect("lens pass prepared before frame")
                .record(frame, plan);
        }
        if let Some(plan) = &post.defocus {
            let bloom = self
                .passes
                .bloom
                .as_ref()
                .expect("bloom pass prepared before frame");
            self.passes
                .view_blur
                .as_ref()
                .expect("view blur pass prepared before frame")
                .record(frame, plan, bloom);
        }
        let (size, view_size) = (viewing.size, viewing.view_size);
        if let Some(plan) = &post.upscale {
            let mut pass =
                (frame.render(plan.pass)).expect("the graph's own images are always there");
            let upscale = self
                .passes
                .upscale
                .as_ref()
                .expect("upscale pass prepared before frame");
            let (colors, ids) = plan.sampled;
            let (colors, ids) = (
                colors.map(|c| pass.sampled(c)),
                ids.map(|i| pass.sampled(i)),
            );
            match (colors, ids) {
                (Some(colors), ids) => upscale.draw(&mut pass, colors, ids, size, view_size),
                (None, Some(ids)) => upscale.draw_ids(&mut pass, ids, size, view_size),
                (None, None) => unreachable!("an upscale samples colors or IDs"),
            }
        }
        if let Some(canvas) = &post.canvas {
            let mut pass =
                (frame.render(canvas.pass)).expect("the graph's own images are always there");
            let (canvas_data, on_canvas) = (lit.canvas_data, prepared.on_canvas);
            let meshes = &self.passes.meshes;
            counts += draw_canvas(meshes, &mut pass, data, view_size, canvas_data, on_canvas)?;
        }
        Ok(counts)
    }

    /// Records what the view shows in its place, if anything, reads its IDs back, then tonemaps,
    /// outlines and reads back what it shows. Returns what the outline drew alone.
    fn record_finish(
        &mut self,
        frame: &mut Frame<'_>,
        finish: &Finish,
        data: &RenderData<'_>,
        viewing: &Viewing<'_>,
        inputs: FinishInputs<'_>,
        grading: u64,
    ) -> Result<DrawCounts> {
        let FinishInputs {
            shared,
            skin_buffer,
            emitted,
        } = inputs;
        let mut counts = DrawCounts::default();
        if let Some(plan) = &finish.view_mode {
            let pass = self
                .passes
                .view_mode
                .as_ref()
                .expect("made by the frame that planned it");
            pass.record(frame, plan);
        }
        if let Some(plan) = &finish.trace {
            // The path tracer's data. Of what the view samples, it holds only the sky's light,
            // which the tracer's pass samples. Paths find shadows, occlusion and reflections by
            // their rays, and the fog by its own data: they scatter the sky's and the sun's light in it
            // themselves, and leave the haze out. The data holds the lights as uploaded, not as
            // the binning pass copies them, because the tracer doesn't wait for the binning pass.
            // Those start past an image sky's sun, the first of them, which paths take from the
            // sky's image.
            let skipped = u32::from(viewing.image_sun).min(shared.light_count);
            let traced_data = |sampled: &dyn Fn(ImageId) -> u32| {
                let lit = sky_data(viewing, sampled);
                FrameData {
                    sky: lit.map(|sky| sky.data).unwrap_or_default(),
                    sky_turn: lit.map_or([1.0, 0.0], |sky| sky.turn),
                    lights: shared.lights + u64::from(skipped) * size_of::<GpuLight>() as u64,
                    light_count: shared.light_count - skipped,
                    fog: FogData::new(data.fog, lit.map(|_| 0.0), None, shared.exposure, None),
                    ..*shared
                }
            };
            // The opacity bake and the emitter tree passes read only the materials of `shared`.
            let partial = frame.upload(bytemuck::bytes_of(shared))?.address();
            let trace = (self.passes.trace.as_mut()).expect("made by the frame that planned it");
            let traced = (self.passes.traced.as_mut()).expect("made when tracing is enabled");
            *self.light_read = trace.record(
                frame,
                plan,
                traced,
                &self.passes.meshes,
                skin_buffer,
                partial,
                traced_data,
            )?;
        }
        if let Some(read) = finish.read_ids {
            let picked = self.picks.take(frame.number(), Some(viewing.view_size));
            frame.read_ids(read, picked)?;
        }
        let look = Look {
            grading,
            ..finish.look
        };
        let kept = [
            (finish.sdr, OutputLight::SDR),
            (finish.hdr, viewing.light.held()),
        ];
        for (kept, light) in kept {
            let Some((_, tonemap)) = kept else {
                continue;
            };
            let mut pass =
                (frame.render(tonemap)).expect("the graph's own images are always there");
            (self.passes.tonemap).draw(&mut pass, None, finish.sources(), look, light);
        }
        if let (Some(plan), Some(outline)) = (&finish.outline, data.outline) {
            let exposure = shared.exposure;
            counts += self.record_alone(frame, &plan.alone, data, viewing, exposure, emitted)?;
            self.passes
                .outline
                .as_ref()
                .expect("outline pass prepared before frame")
                .record(frame, plan, outline);
        }
        if let Some(read) = finish.read_view {
            self.view_read.record(frame, read)?;
        }
        if let Some(read) = finish.read_light {
            *self.light_read = frame.number();
            frame.read_image(read)?;
        }
        Ok(counts)
    }

    /// Draws what the frame outlines alone ([`Outlined`]), as `alone` planned it, and returns what
    /// it drew. It draws unjittered, so that antialiasing over frames doesn't shake the outline.
    fn record_alone(
        &mut self,
        frame: &mut Frame<'_>,
        alone: &Alone,
        data: &RenderData<'_>,
        viewing: &Viewing<'_>,
        exposure: f32,
        emitted: Option<Emitted>,
    ) -> Result<DrawCounts> {
        // Unlit frame data: only the shape matters.
        let seen = self.frame_data(data, exposure, 0, 0);
        let seen = frame.upload(bytemuck::bytes_of(&seen))?.address();
        let Passes {
            meshes,
            outlined,
            particles,
            ..
        } = &mut *self.passes;
        let facing = data.viewpoint.rotation;
        let born =
            emitted.map(|emitted| particles.draws(emitted, facing * Vec3::X, facing * Vec3::Y));
        let solid = (alone.solid, &outlined.solid, Outlined::SOLID);
        let shaded = (alone.shaded).map(|(pass, _)| (pass, &outlined.shaded, Outlined::SHADED));
        let mut counts = DrawCounts::default();
        for (pass, draws, way) in std::iter::once(solid).chain(shaded) {
            let uploaded = meshes.upload_draws(frame, draws)?;
            let mut pass = (frame.render(pass)).expect("the graph's own images are always there");
            counts += meshes.draw(
                &mut pass,
                viewing.unjittered,
                seen,
                false,
                viewing.view_size,
                draws,
                uploaded,
                Runs::All,
                way,
                born.as_ref(),
                None,
            )?;
        }
        Ok(counts)
    }
}

/// What a pass draws: what the culling's view in `slot` kept, or every run if the frame culls
/// nothing.
fn runs(cull: Option<&CullPlan>, slot: usize) -> Runs<'_> {
    match cull {
        Some(plan) => Runs::Culled(plan, slot),
        None => Runs::All,
    }
}
