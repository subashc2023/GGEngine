//! Drawing a pass's runs: what each draw pushes and reads, and its level of detail.

use std::mem::offset_of;
use std::ops::Range;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::math::{Mat4, Vec2, Vec3, Vec4};
#[cfg(doc)]
use gg_gpu::Format;
use gg_gpu::{Faces, Frame, Pass};

use super::casters::Moves;
use super::{CullPlan, FIRST, GpuMesh, GpuShader, Lods, MeshPass, RunSlot, drawable};
use crate::draws::Run;
use crate::particles::ParticleDraws;
use crate::{DrawCounts, Draws};

/// The addresses of a frame's draws' transforms, IDs and parameters, as [`MeshPass::upload_draws`]
/// copied them. 0 for none.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Uploaded {
    pub(super) transforms: u64,
    pub(super) ids: u64,
    pub(super) params: u64,
    /// Kept sprites' slots ([`Draws::extend_kept_sprites`]).
    pub(super) slots: u64,
}

/// Arena bytes `(total, largest)` that [`MeshPass::upload_draws`] writes for `draws`.
pub(crate) fn draws_bytes(draws: &Draws) -> (u64, u64) {
    let aligned = |bytes: usize| (bytes as u64).next_multiple_of(16);
    let parts = [
        aligned(draws.transforms.len() * size_of::<Mat4>()),
        aligned(draws.ids.len() * size_of::<[u32; 2]>()),
        aligned(draws.params.len()),
        aligned(draws.slots.len() * size_of::<u32>()),
    ];
    let total = parts.into_iter().fold(0u64, u64::saturating_add);
    let largest = parts.into_iter().max().unwrap_or(0);
    (total, largest)
}

impl MeshPass {
    /// Copies `draws`' transforms, IDs and parameters into the frame.
    ///
    /// Each array is copied once, for every pass and the culling.
    pub(crate) fn upload_draws(
        &mut self,
        frame: &mut Frame<'_>,
        draws: &Draws,
    ) -> Result<Uploaded> {
        let params = self.remap_draw_params(draws);
        // An upload per array, so each starts 16-byte aligned.
        let mut address = |bytes: &[u8]| -> Result<u64> {
            Ok(if bytes.is_empty() {
                0
            } else {
                frame.upload(bytes)?.address()
            })
        };
        Ok(Uploaded {
            transforms: address(bytemuck::cast_slice(&draws.transforms))?,
            ids: address(bytemuck::cast_slice(&draws.ids))?,
            params: address(params)?,
            slots: address(bytemuck::cast_slice(&draws.slots))?,
        })
    }

    /// Draws `runs` of `draws` and the scene into the pass's target (`view` pixels).
    ///
    /// `frame` is a [`FrameData`]'s address, and `biased` says whether its `mip_bias` is other than
    /// 0. Returns what it drew of the unculled runs.
    ///
    /// - Culled runs writing depth draw first, then the rest in the draws' order, with the scene's
    ///   at its place.
    /// - Shaded, the rest draw around their glass, as [`Part`] says: those writing depth or before
    ///   the scene's place first, then glass that bends light, then other glass, then those after
    ///   the scene's place. [`Way::GlassBacks`] and [`Way::GlassBeyond`] draw only glass that
    ///   bends light, and [`Way::Passing`], [`Way::GlassDepth`] and [`Way::GlassFront`] only
    ///   glass.
    /// - A culled run draws what its view kept, a draw per level. Culled glass draws with the rest,
    ///   what both the view's passes kept.
    /// - Any other run is one instanced draw, or one draw per stretch of instances at one level.
    /// - The scene's runs draw only culled.
    /// - Runs of undrawable or removed meshes or shaders draw nothing, as do runs that aren't
    ///   [`drawable`].
    /// - Particles draw in their place where the pass shades.
    /// - Where `biased`, a model shader's runs sample the view's textures by its derivative-scaled
    ///   pipeline variants when the device ignores anisotropic mip bias.
    ///
    /// # Panics
    ///
    /// - If a run has more instances than Vulkan's 32-bit count.
    /// - If the target isn't what `way` draws into: a [`Format::HDR`] image or a visibility buffer,
    ///   with IDs and depth, or only depth.
    #[expect(
        clippy::too_many_arguments,
        reason = "what a pass draws by, each apart"
    )]
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        view_projection: Mat4,
        frame: u64,
        biased: bool,
        view: [u32; 2],
        draws: &Draws,
        uploaded: Uploaded,
        runs: Runs<'_>,
        way: Way,
        particles: Option<&ParticleDraws<'_>>,
        lod_floor: Option<&LodView>,
    ) -> Result<DrawCounts> {
        let _zone = gg_core::zone!();
        let mut drawn = DrawCounts::default();
        let lod_view = LodView::new(&view_projection, view);
        // State set so far. Binding a pipeline leaves this state alone. The scissor is the view's
        // own until a run's clip.
        let (mut bound, mut faces, mut clipped) = (None, None, None);
        // The draws before the scene's place, the scene's runs, then the draws after.
        let scene_at = draws.scene_at.unwrap_or(0);
        let order = || {
            let frame_runs = |runs: std::ops::Range<usize>| runs.map(Drawn::Frame);
            (frame_runs(0..scene_at))
                .chain((0..self.scene.runs().len()).map(Drawn::Scene))
                .chain(frame_runs(scene_at..draws.runs.len()))
        };
        let (culled, culled_drawn, rest) = match runs {
            Runs::Culled(plan, slot) => (Some((plan, slot)), true, false),
            Runs::CulledThenRest(plan, slot) => (Some((plan, slot)), true, true),
            // Culled glass draws both of the view's passes' kept instances, and other culled runs
            // aren't drawn, so the slot is never read.
            Runs::Rest(plan) => (Some((plan, FIRST)), false, true),
            Runs::All => (None, false, true),
        };
        // The culled runs, then the rest. The rest don't hide the culled runs.
        let mut stages = [Stage::Culled; 6];
        let mut count = 0;
        let mut stage = |next| {
            stages[count] = next;
            count += 1;
        };
        let part = match way {
            Way::Shaded { part, .. } => Some(part),
            _ => None,
        };
        if matches!(way, Way::GlassBacks | Way::GlassBeyond) {
            stage(Stage::Backs);
        } else if let Way::Passing(_) = way {
            stage(Stage::Passing);
        } else if matches!(way, Way::GlassDepth | Way::GlassFront) {
            stage(Stage::GlassDepth);
        } else if part == Some(Part::BehindGlass) {
            stage(Stage::BehindGlass);
        } else {
            if culled.is_some() && culled_drawn && part != Some(Part::FromGlass) {
                stage(Stage::Culled);
            }
            match part {
                _ if !rest => {}
                None => stage(Stage::Rest),
                Some(part) => {
                    if part != Part::FromGlass {
                        stage(Stage::BeforeGlass);
                    }
                    if part != Part::BeforeGlass {
                        for next in [
                            Stage::Bending,
                            Stage::BendingInside,
                            Stage::Glass,
                            Stage::AfterGlass,
                        ] {
                            stage(next);
                        }
                    }
                }
            }
        }
        let staged = stages[..count]
            .iter()
            .flat_map(|&stage| order().map(move |run| (run, stage)));
        for (drawn_run, stage) in staged {
            // Its mesh, shader and faces, the draws' run if it's theirs, and its culled-run index
            // if culled.
            let (run, culled_run) = match drawn_run {
                Drawn::Frame(i) => {
                    let run = &draws.runs[i];
                    let culled_run = if culled.is_some() {
                        match self.culling.run_slot(i) {
                            RunSlot::Culled(idx) => Some(idx as usize),
                            RunSlot::Merged => continue,
                            RunSlot::Unculled => None,
                        }
                    } else {
                        None
                    };
                    ((run.mesh, run.shader, run.faces, Some(run)), culled_run)
                }
                Drawn::Scene(i) => {
                    let run = &self.scene.runs()[i];
                    let culled_run = culled.and_then(|_| self.culling.of_scene(i));
                    ((run.mesh, run.shader, run.faces, None), culled_run)
                }
            };
            let (mesh, shader, run_faces, run) = run;
            // The scene's runs draw only culled.
            if run.is_none() && culled_run.is_none() {
                continue;
            }
            // A shadow map of what holds still leaves out the runs that all move, and one of what
            // moves, the runs none of which does.
            if let Way::Shadows(casting) = way {
                let moves = match drawn_run {
                    Drawn::Frame(i) => self.casters.moves(false, i),
                    Drawn::Scene(i) => self.casters.moves(true, i),
                };
                if casting.skips(moves) {
                    continue;
                }
            }
            let (mesh_index, shader_index) = (mesh, shader);
            let registered = (self.meshes.as_slice(), self.shaders.as_slice());
            let params = run.map(|run| (run.params.len(), run.instances.len()));
            let warned = &self.misfit_warned;
            let Some((mesh, shader)) = drawable(registered, warned, (mesh, shader), params) else {
                continue;
            };
            // Each run draws in its turn: culled runs writing depth with the culled, the rest after,
            // culled glass among them, around it where shaded.
            let culled_depth = culled_run.is_some() && shader.writes_depth;
            let (bends, passes) = (shader.refracts(), shader.has_through);
            let before_scene = matches!(drawn_run, Drawn::Frame(i) if i < scene_at);
            let after = !culled_depth && !bends && !passes;
            let turn = match stage {
                Stage::Culled => culled_depth,
                Stage::Rest => !culled_depth,
                Stage::BeforeGlass => after && (shader.writes_depth || before_scene),
                Stage::Bending | Stage::BendingInside | Stage::Backs => !culled_depth && bends,
                Stage::Glass => !culled_depth && passes,
                Stage::AfterGlass => after && !shader.writes_depth && !before_scene,
                Stage::BehindGlass => {
                    after && !shader.writes_depth && !before_scene && shader.splits
                }
                Stage::Passing => shader.passes_light(),
                Stage::GlassDepth => !culled_depth && (bends || passes),
            };
            if !turn {
                continue;
            }
            // The run's clip as a scissor. A run whose clip the view doesn't show draws nothing.
            let clip = run.and_then(|run| run.clip);
            if clip != clipped {
                let (origin, size) =
                    clip.map_or(([0, 0], view), |clip| scissor(clip, view_projection, view));
                if size.contains(&0) {
                    continue;
                }
                pass.set_scissor(origin, size);
                clipped = clip;
            }
            // An emitter's particles draw on the quad and take its indices. They are never culled.
            if let Some(index) = run.and_then(|run| run.particles) {
                if let (Way::Shaded { .. }, Some(particles)) = (way, particles) {
                    pass.begin_label(c"particles");
                    drawn += particles.draw(pass, &mesh.indices, index, view_projection, frame);
                    pass.end_label();
                    // Particles bound their own pipeline and faces in place of the runs'.
                    (bound, faces) = (None, None);
                }
                continue;
            }
            // A run culled by meshlets draws by its shader's meshlet geometry.
            let by_meshlets = (culled.zip(culled_run))
                .is_some_and(|(culled, run)| self.by_meshlets(culled, run, way));
            let depth_equal = matches!(
                way,
                Way::Shaded {
                    depth_prepassed: true,
                    ..
                }
            ) && stage == Stage::Culled
                && shader.prepass_depth();
            let Some(variant) = shader.variant_for(way, by_meshlets, biased, depth_equal) else {
                continue;
            };
            let pipeline = self.pipeline(shader, variant);
            if bound != Some((shader_index, variant)) {
                pass.set_pipeline(pipeline);
                bound = Some((shader_index, variant));
            }
            let flipped =
                matches!(way, Way::BackFaces | Way::GlassBacks) || stage == Stage::BendingInside;
            let run_faces = match (way, flipped, run_faces) {
                (Way::Passing(_) | Way::GlassDepth | Way::GlassBeyond, _, _) => Faces::Both,
                (_, true, Faces::CounterClockwise) => Faces::Clockwise,
                (_, true, Faces::Clockwise) => Faces::CounterClockwise,
                _ => run_faces,
            };
            if faces != Some(run_faces) {
                pass.set_faces(run_faces);
                faces = Some(run_faces);
            }
            let push = Push {
                clip_from_world: view_projection,
                vertices: self.vertices_address(mesh_index, mesh),
                // Each draw sets its instances' addresses.
                transforms: 0,
                ids: 0,
                params: 0,
                view: view.map(|side| side as f32),
                frame,
                // A meshlet draw sets them. A culled draw of the game's view sets its last-frame
                // transforms.
                meshlets: 0,
                // 1 tells glass that bends light that it draws its solids' back faces seen from
                // inside them. Passing, it's the cascade.
                draw: match way {
                    Way::Passing(cascade) => cascade,
                    _ => u32::from(stage == Stage::BendingInside),
                },
                previous: 0,
            };
            pass.begin_label(&shader.label);
            let transforms = &draws.transforms;
            // The run drawn once: what the view kept of it if culled, glass's in both its passes
            // where it shades; else its instances.
            let draw_once = |pass: &mut Pass<'_, '_>| match (culled, culled_run, run) {
                (Some((plan, slot)), Some(culled_run), _) => {
                    let slots: &[usize] = if shader.writes_depth || matches!(way, Way::Passing(_)) {
                        &[slot]
                    } else {
                        &[FIRST, plan.second()]
                    };
                    for &slot in slots {
                        self.draw_culled(pass, mesh, push, (plan, slot), culled_run, way);
                    }
                    DrawCounts::default()
                }
                (_, _, Some(run)) if let Some(slots) = &run.slots => {
                    let table = self.kept_sprites.address();
                    draw_kept(pass, mesh, push, (table, uploaded.slots), slots.clone())
                }
                (_, _, Some(run)) => {
                    let instances = Instances {
                        run,
                        uploaded,
                        params_size: shader.params_size,
                    };
                    draw_run(
                        pass, mesh, push, instances, &lod_view, lod_floor, transforms,
                    )
                }
                _ => unreachable!("the scene's runs draw only as they're culled"),
            };
            // Where it shades, a shader with a through pipeline multiplies what's behind it by what
            // passes through first.
            if let Some(through) = shader.through_variant(way, by_meshlets, biased) {
                pass.set_pipeline(self.pipeline(shader, through));
                drawn += draw_once(pass);
                pass.set_pipeline(pipeline);
            }
            drawn += draw_once(pass);
            pass.end_label();
        }
        if clipped.is_some() {
            pass.set_scissor([0, 0], view);
        }
        Ok(drawn)
    }

    /// Whether `draws` or the scene draw glass that bends light, whose solids' back faces draw
    /// before a view's pass splits at its glass ([`Part`]).
    ///
    /// The runs say so before the culling keeps any of them, so a frame draws them for such glass
    /// out of view too.
    pub(crate) fn bends(&self, draws: &Draws) -> bool {
        let shaders = self.shaders.as_slice();
        let refracts = |shader: u32| {
            (shaders.get(shader as usize).and_then(Option::as_ref)).is_some_and(|s| s.refracts())
        };
        (draws.runs.iter()).any(|run| refracts(run.shader))
            || (self.scene.runs().iter()).any(|run| refracts(run.shader))
    }

    /// Whether `draws` or the scene draw glass: it casts what it lets through of the shadows'
    /// light ([`Way::Passing`]), and a view's pass splits at it ([`Part`]). The runs say so before
    /// the culling keeps any of them, so a frame does both for glass out of view too.
    pub(crate) fn passes_light(&self, draws: &Draws) -> bool {
        let shaders = self.shaders.as_slice();
        let passes = |shader: u32| {
            (shaders.get(shader as usize).and_then(Option::as_ref))
                .is_some_and(GpuShader::passes_light)
        };
        (draws.runs.iter()).any(|run| passes(run.shader))
            || (self.scene.runs().iter()).any(|run| passes(run.shader))
    }

    /// Whether `draws` blend after the scene's place by shaders that split at glass, emitters'
    /// particles among them: a view drawing glass then splits them there ([`Part::BehindGlass`]).
    pub(crate) fn splits(&self, draws: &Draws) -> bool {
        let shaders = self.shaders.as_slice();
        let splits = |shader: u32| {
            (shaders.get(shader as usize).and_then(Option::as_ref)).is_some_and(|s| s.splits)
        };
        let scene_at = draws.scene_at.unwrap_or(0);
        (draws.runs[scene_at.min(draws.runs.len())..].iter()).any(|run| splits(run.shader))
    }

    /// Whether culled run `run` draws by its kept meshlets as `way` draws into `culled`'s view
    /// (its plan and slot).
    ///
    /// It does if the view has meshlet room and the culling kept the meshlets. The run's far sides
    /// draw by its levels' indices instead, because the culling drops meshlets facing away.
    pub(super) fn by_meshlets(
        &self,
        (plan, slot): (&CullPlan, usize),
        run: usize,
        way: Way,
    ) -> bool {
        way != Way::BackFaces && plan.draws_meshlets(slot, &self.culling, run)
    }
}

/// The pixels of a `view`-sized view inside `clip` ([`Draws::clip`]) as `view_projection` shows it.
///
/// The pixels are the box round the clip's corners, at the nearest pixel edges, within the view.
/// Returns their origin and size, from the view's top left.
pub(super) fn scissor(
    clip: [Vec2; 2],
    view_projection: Mat4,
    view: [u32; 2],
) -> ([u32; 2], [u32; 2]) {
    let [least, most] = clip;
    let size = Vec2::new(view[0] as f32, view[1] as f32);
    let corners = [
        least,
        Vec2::new(most.x, least.y),
        most,
        Vec2::new(least.x, most.y),
    ];
    let (mut low, mut high) = (Vec2::INFINITY, Vec2::NEG_INFINITY);
    for corner in corners {
        let at = view_projection * corner.extend(0.0).extend(1.0);
        // Vulkan's clip space is -1 at the view's left and top, and 1 at its right and bottom.
        let pixel = (at.truncate().truncate() / at.w + 1.0) / 2.0 * size;
        (low, high) = (low.min(pixel), high.max(pixel));
    }
    let [low, high] = [low, high].map(|edge| edge.round().clamp(Vec2::ZERO, size));
    let extent = (high - low).max(Vec2::ZERO);
    // A NaN clip, such as one past the camera, casts to none.
    (
        [low.x as u32, low.y as u32],
        [extent.x as u32, extent.y as u32],
    )
}

/// How [`MeshPass::draw`] draws a pass's runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    /// Into HDR colors: every run, or `part` of them. Beside a visibility buffer, every run except
    /// those the buffer shades. When `depth_prepassed`, culled runs whose shader participates in
    /// the depth prepass test `EQUAL` against the shared depth buffer.
    Shaded {
        beside_visibility: bool,
        depth_prepassed: bool,
        part: Part,
    },
    /// Into a shadow map, by the shadow pipelines of runs that write depth: those `Casting`
    /// names.
    Shadows(Casting),
    /// Only depth, for the view's ambient occlusion, by the depth pipelines of runs that write
    /// depth. Beside a visibility buffer, not the runs the buffer holds.
    Depth { beside_visibility: bool },
    /// Normals and motion for reflections and ambient occlusion, where nearest in [`Way::Depth`]'s
    /// depth.
    ///
    /// They are drawn by the opaque and masked model shaders' normals pipelines. Beside a
    /// visibility buffer, not the runs the buffer covers. Reflections find the rest's normals from
    /// depth.
    Normals { beside_visibility: bool },
    /// World motion for ambient occlusion when reflections don't draw normals, where nearest in
    /// [`Way::Depth`]'s depth.
    ///
    /// Drawn by the opaque and masked model shaders' motion pipelines. Beside a visibility buffer,
    /// not the runs the buffer covers.
    Motion { beside_visibility: bool },
    /// The depth of the far sides of what's opaque, for reflections.
    ///
    /// It draws culled runs, by the depth pipelines of those that write depth, with faces flipped.
    /// Meshlet runs draw by their levels' indices. Double-sided runs draw both sides, covering
    /// what's behind them.
    BackFaces,
    /// Into a visibility buffer: culled runs drawn by meshlets, of the opaque and masked model
    /// shaders.
    Visibility,
    /// Into the canvas's colors, which keep what shows through them: sprites, circles, glyphs and
    /// panels.
    Canvas,
    /// The back faces of solids' glass that bends light, into their own depth and normals, for its
    /// rays to find where they leave (`shaders/refraction.slang`). It draws the shader of such
    /// glass's runs by its back faces' pipeline, with faces flipped.
    GlassBacks,
    /// What solids' glass that bends light, past [`Way::GlassBacks`]'s nearest faces, takes of the
    /// light behind it, summed in any order: a bottle's far wall. It draws the same runs, both
    /// sides of each triangle.
    GlassBeyond,
    /// What glass lets through of the shadows' light, into that cascade's map of it
    /// ([`crate::shadow`]): glass, what the culling's view in its slot kept of culled runs, by its
    /// passing pipelines, both sides of each triangle.
    Passing(u32),
    /// The depth of the view's nearest glass, alone, at which what blends splits
    /// ([`Part::BehindGlass`]): glass, as [`Way::Shaded`] draws it, by its glass depth pipelines,
    /// both sides of each triangle.
    GlassDepth,
    /// The normals of the view's nearest glass, its roughness beside them, and its depth, for its
    /// rays to set out from ([`crate::reflections::GlassRays`]): glass, by the faces that
    /// [`Way::Shaded`] draws of it.
    GlassFront,
}

/// Which of the runs [`Way::Shaded`] draws, where a view's pass splits at its glass, which then
/// reads the view as drawn before glass ([`crate::behind`]).
///
/// Whole, a pass draws what's opaque, and what draws before the scene's place, then glass that
/// bends light, then other glass, then what draws after the scene's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// All of them.
    Whole,
    /// Up to the glass.
    BeforeGlass,
    /// What draws after the scene's place by shaders that split at glass
    /// ([`shader::Added::splits`](crate::shader::Added::splits)), before the glass. They draw
    /// only their fragments behind the view's nearest glass, as the frame's data says
    /// ([`SplitData`](crate::behind::SplitData)), which glass then covers.
    BehindGlass,
    /// From the glass on. Where the frame's data splits what blends at glass, shaders that split
    /// draw only their fragments not behind it.
    FromGlass,
}

/// Which runs a stage of [`MeshPass::draw`] draws, each in the draws' order with the scene's at its
/// place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Culled runs that write depth.
    Culled,
    /// The rest: in every way but [`Way::Shaded`], [`Way::GlassBacks`] and [`Way::GlassBeyond`].
    Rest,
    /// The rest before the glass: those writing depth, and those before the scene's place.
    BeforeGlass,
    /// Glass that bends light, its front faces, and its solids' back faces seen from inside them,
    /// as `Push::draw` 1 tells its shader. So a front face's depth hides the back faces behind it.
    Bending,
    BendingInside,
    /// Other glass.
    Glass,
    /// The rest after the glass: what blends after the scene's place.
    AfterGlass,
    /// [`Part::BehindGlass`]'s: what blends after the scene's place by shaders that split.
    BehindGlass,
    /// [`Way::GlassBacks`]'s and [`Way::GlassBeyond`]'s.
    Backs,
    /// [`Way::Passing`]'s.
    Passing,
    /// [`Way::GlassDepth`]'s and [`Way::GlassFront`]'s.
    GlassDepth,
}

/// Which casters a shadow map takes, as its pass draws them and its culling keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Casting {
    /// All: a cascade's map drawn afresh.
    All,
    /// What holds still: a map kept of it, and the map past the cascades drawn afresh.
    Still,
    /// What moves: a map with it drawn over what holds still.
    Moving,
    /// Glass, moving or still: the cascades' maps of what passes of the shadows' light, drawn
    /// afresh each frame ([`Way::Passing`]).
    Passing,
}

impl Casting {
    /// Whether it takes none of a run of which `moves` move, whatever its instances.
    fn skips(self, moves: Moves) -> bool {
        matches!(
            (self, moves),
            (Self::Still, Moves::All) | (Self::Moving, Moves::None)
        )
    }
}

/// Which of a frame's runs [`MeshPass::draw`] draws.
#[derive(Clone, Copy)]
pub(crate) enum Runs<'p> {
    /// Only what the culling's view in that slot kept: the game's view's first pass, or a
    /// cascade's.
    Culled(&'p CullPlan, usize),
    /// What the culling's view in that slot kept, then the rest: the game's view's second pass.
    CulledThenRest(&'p CullPlan, usize),
    /// Only the unculled runs and culled glass: the game's view's pass after fog. Fog fogs the
    /// earlier passes. The unculled runs are what blends, and opaque runs past the culling's budget.
    Rest(&'p CullPlan),
    /// Every run, at CPU-picked levels: the canvas, or a view whose frame culls none.
    All,
}

/// A run a pass draws: the draws' run of that index, or the scene's.
#[derive(Clone, Copy)]
enum Drawn {
    Frame(usize),
    Scene(usize),
}

/// Pixels a level's error may span on screen for a draw to use the level.
///
/// It is one, the least a view resolves.
const LOD_ERROR_PIXELS: f32 = 1.0;

/// What picking levels of detail needs of a pass's view.
///
/// It comes from `C`, the view's world-to-clip matrix: a projection times a rigid view. In both
/// projections, clip W is the distance ahead of the camera. Perspective's fourth row is
/// (0, 0, -1, 0), and orthographic's is (0, 0, 0, 1). Clip X's and Y's rows are the projection's
/// scale times a rotation row. So their XYZ's length is the scale: clip units (half the view) per
/// world unit where W is 1.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct LodView {
    /// `C`'s fourth row. A point's clip W is the row's dot product with the point, with W 1.
    pub(crate) w: Vec4,
    /// The length of `w`'s XYZ: W's change per world unit of distance, 1 under perspective and 0
    /// under orthographic.
    pub(crate) w_slope: f32,
    /// Pixels a world unit spans where W is 1, the larger of across and down.
    pub(crate) pixels_per_unit: f32,
}

impl LodView {
    pub(crate) fn new(view_projection: &Mat4, view: [u32; 2]) -> Self {
        let w = view_projection.row(3);
        let pixels = |axis: usize| {
            let clip_units = view_projection.row(axis).truncate().length();
            clip_units * view[axis] as f32 / 2.0
        };
        Self {
            w,
            w_slope: w.truncate().length(),
            pixels_per_unit: pixels(0).max(pixels(1)),
        }
    }

    /// The world error that spans [`LOD_ERROR_PIXELS`] at `lods`' sphere's nearest point, in the
    /// mesh's own units, or `None` if the sphere reaches the camera's plane or the view is
    /// degenerate.
    fn allowed(&self, lods: &Lods, transform: &Mat4) -> Option<f32> {
        let axes = [transform.x_axis, transform.y_axis, transform.z_axis];
        let scale_squared = axes.map(|axis| axis.truncate().length_squared());
        let scale = scale_squared[0]
            .max(scale_squared[1])
            .max(scale_squared[2])
            .sqrt();
        let center = transform.transform_point3(lods.center);
        let w = self.w.truncate().dot(center) + self.w.w;
        let near = w - lods.radius * scale * self.w_slope;
        if near > 0.0 && self.pixels_per_unit > 0.0 {
            Some(LOD_ERROR_PIXELS * near / (scale * self.pixels_per_unit))
        } else {
            None
        }
    }

    /// The coarsest of `lods`' levels whose error spans at most [`LOD_ERROR_PIXELS`] where the mesh
    /// is nearest.
    ///
    /// Else level 0, such as when the mesh reaches the camera's plane. The error spans
    /// `error * scale * pixels_per_unit / near` pixels. `scale` is `transform`'s longest axis, and
    /// `near` is the W of the sphere's nearest point (W less the radius).
    pub(super) fn level(&self, lods: &Lods, transform: &Mat4) -> usize {
        self.level_at_least(lods, transform, None)
    }

    /// The coarsest of `lods`' levels whose error spans at most [`LOD_ERROR_PIXELS`] where the mesh
    /// is nearest, never finer than `floor`'s level where the sphere lies ahead of `floor`'s plane.
    ///
    /// Else level 0, such as when the mesh reaches this view's plane. Shadow passes floor with the
    /// game's view so a finer caster never self-shadows a coarser receiver (`choose` in
    /// `shaders/cull.slang`).
    pub(super) fn level_at_least(
        &self,
        lods: &Lods,
        transform: &Mat4,
        floor: Option<&Self>,
    ) -> usize {
        let Some(mut allowed) = self.allowed(lods, transform) else {
            return 0;
        };
        if let Some(floor_allowed) = floor.and_then(|floor| floor.allowed(lods, transform))
            && floor_allowed > allowed
        {
            allowed = floor_allowed;
        }
        // Errors never decrease by level, so the last to pass is the coarsest. A NaN passes none.
        (lods.levels.iter())
            .rposition(|lod| lod.error <= allowed)
            .unwrap_or(0)
    }

    /// Estimates the screen-space area in pixels of an average LOD-0 triangle of an instance at
    /// `transform`.
    ///
    /// Returns `0.0` when `mean_tri_area <= 0.0`, the view is degenerate, or the bounding sphere
    /// lies wholly behind the camera plane (`w + extent <= 0.0`).
    pub(super) fn tri_screen_area(&self, lods: &Lods, mean_tri_area: f32, transform: &Mat4) -> f32 {
        if mean_tri_area <= 0.0
            || !mean_tri_area.is_finite()
            || self.pixels_per_unit <= 0.0
            || !self.pixels_per_unit.is_finite()
        {
            return 0.0;
        }
        let mut s = [
            transform.x_axis.truncate().length(),
            transform.y_axis.truncate().length(),
            transform.z_axis.truncate().length(),
        ];
        if s[0] < s[1] {
            s.swap(0, 1);
        }
        if s[1] < s[2] {
            s.swap(1, 2);
        }
        if s[0] < s[1] {
            s.swap(0, 1);
        }
        let [s0, s1, _] = s;
        let area_scale = s0 * s1;
        let center = transform.transform_point3(lods.center);
        let w = self.w.truncate().dot(center) + self.w.w;
        let extent = lods.radius * s0 * self.w_slope;
        if w + extent <= 0.0 || !w.is_finite() || !extent.is_finite() {
            return 0.0;
        }
        let d = w.max(0.25 * extent).max(0.1);
        let scale = self.pixels_per_unit / d;
        let area = mean_tri_area * area_scale * scale * scale;
        if area.is_finite() { area } else { 0.0 }
    }
}

/// A run's instances, where they were uploaded.
#[derive(Clone, Copy)]
struct Instances<'a> {
    run: &'a Run,
    uploaded: Uploaded,
    /// Bytes of one instance's parameters.
    params_size: usize,
}

/// Draws `instances` of `mesh` directly with `push`, setting the instances per draw.
///
/// It makes one instanced draw, or one draw per stretch of consecutive instances at the level
/// `view` picks, in order. Returns what it drew.
fn draw_run(
    pass: &mut Pass<'_, '_>,
    mesh: &GpuMesh,
    push: Push,
    instances: Instances<'_>,
    view: &LodView,
    floor: Option<&LodView>,
    transforms: &[Mat4],
) -> DrawCounts {
    let Instances {
        run,
        uploaded,
        params_size,
    } = instances;
    let lods = &mesh.lods;
    let level_at = |i: usize| match lods.levels.as_slice() {
        [_] => 0,
        _ => view.level_at_least(lods, &transforms[i], floor),
    };
    let mut drawn = DrawCounts::default();
    let (mut start, end) = (run.instances.start, run.instances.end);
    let mut level = level_at(start);
    for i in start + 1..=end {
        let next = if i < end { level_at(i) } else { usize::MAX };
        if next == level {
            continue;
        }
        let count =
            u32::try_from(i - start).expect("a run's instances fit the 32-bit count Vulkan takes");
        // The draw's parameters are the run's, from where the draw's instances are in the run.
        let params = if params_size == 0 {
            0
        } else {
            let at = run.params.start + (start - run.instances.start) * params_size;
            uploaded.params + at as u64
        };
        let push = Push {
            transforms: uploaded.transforms + (start * size_of::<Mat4>()) as u64,
            ids: uploaded.ids + (start * size_of::<[u32; 2]>()) as u64,
            params,
            // Bound the sprite shader's reads of adjacent tiles to this draw.
            draw: if run.shader == crate::sprite::SHADER.index {
                count
            } else {
                push.draw
            },
            ..push
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        let lod = lods.levels[level];
        pass.draw_indexed(&mesh.indices, lod.start, lod.count, 0, count);
        drawn += DrawCounts {
            draws: 1,
            instances: count as usize,
            triangles: lod.count as usize / 3 * count as usize,
        };
        (start, level) = (i, next);
    }
    drawn
}

/// Draws kept sprites `slots` of the draws' slots, uploaded at `uploaded`, from the renderer's table
/// at `table`, as one instanced draw of `mesh`. Returns what it drew.
fn draw_kept(
    pass: &mut Pass<'_, '_>,
    mesh: &GpuMesh,
    push: Push,
    (table, uploaded): (u64, u64),
    slots: Range<usize>,
) -> DrawCounts {
    // No table yet: no sprite was set, so none draws.
    if table == 0 || slots.is_empty() {
        return DrawCounts::default();
    }
    let count = u32::try_from(slots.len()).expect("a run's slots fit Vulkan's 32-bit count");
    let push = Push {
        transforms: table,
        params: uploaded + (slots.start * size_of::<u32>()) as u64,
        ..push
    };
    pass.push_constants(bytemuck::bytes_of(&push));
    let lod = mesh.lods.levels[0];
    pass.draw_indexed(&mesh.indices, lod.start, lod.count, 0, count);
    DrawCounts {
        draws: 1,
        instances: count as usize,
        triangles: lod.count as usize / 3 * count as usize,
    }
}

/// What the mesh pass pushes before each draw: `Push` in `shaders/mesh.slang`.
///
/// Games' shaders read its start ([`Shaders::add`](crate::Shaders::add)). The matrix leads, so
/// offsets match under every Slang push-constant layout. IDs precede parameters, so a shader taking
/// no parameters ends its struct after its last member. Later fields were appended, moving no
/// offset games declare. Shaders without parameters can't read the later fields.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
pub(crate) struct Push {
    /// From the world to clip space, column-major.
    pub(crate) clip_from_world: Mat4,
    /// Address of the mesh's vertices.
    pub(crate) vertices: u64,
    /// Address of the instances' transforms.
    pub(crate) transforms: u64,
    /// Address of the instances' IDs, each the low and high halves of a 64-bit number.
    pub(crate) ids: u64,
    /// Address of the instances' parameters; 0 for a shader that takes none.
    pub(crate) params: u64,
    /// The pass's view size in pixels, across then down.
    pub(crate) view: [f32; 2],
    /// The address of a [`FrameData`].
    pub(crate) frame: u64,
    /// For a culled run's meshlet draw, the culling's draw address, with its kept meshlets
    /// following. Else 0.
    pub(crate) meshlets: u64,
    /// For a visibility-buffer draw: 1 past twice its culled run's index, plus 1 in the second
    /// pass, as the buffer holds it. For a direct sprite draw, its instance count.
    pub(crate) draw: u32,
    /// Transforms past each instance's transform to its last-frame one.
    ///
    /// The view moves draws by the last-frame transforms. For the game's view's culled draws, they
    /// are where the culling kept them. Else 0: draws read their own transforms, because a layer's
    /// draws are made each frame. So those draws move only with the camera.
    pub(crate) previous: u32,
}

const _: () = {
    assert!(offset_of!(Push, clip_from_world) == 0);
    assert!(offset_of!(Push, vertices) == 64);
    assert!(offset_of!(Push, transforms) == 72);
    assert!(offset_of!(Push, ids) == 80);
    assert!(offset_of!(Push, params) == 88);
    assert!(offset_of!(Push, view) == 96);
    assert!(offset_of!(Push, frame) == 104);
    assert!(offset_of!(Push, meshlets) == 112);
    assert!(offset_of!(Push, draw) == 120);
    assert!(offset_of!(Push, previous) == 124);
    assert!(size_of::<Push>() == 128);
    assert!(size_of::<Push>() <= 128);
};

/// What every draw's shader may read of the frame, through [`Push::frame`].
///
/// It is `Frame` in `shaders/mesh.slang`, field for field. Fields are added at its end, so a
/// shader that reads only the earlier fields keeps to the contract.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
pub(crate) struct FrameData {
    /// The view's position in the world.
    pub(crate) camera: Vec3,
    /// In seconds ([`RenderData::time`](crate::RenderData::time)).
    pub(crate) time: f32,
    /// What lit shading multiplies light by
    /// ([`RenderData::exposure`](crate::RenderData::exposure)).
    pub(crate) exposure: f32,
    /// How many lights the frame has ([`RenderData::lights`](crate::RenderData::lights)).
    pub(crate) light_count: u32,
    /// Address of its lights ([`GpuLight`](crate::light::GpuLight)), in
    /// [`Lighting::lights`](crate::cluster::Lighting::lights)' order, or 0. In the game's view with
    /// lights binned, it addresses the copies the clusters follow
    /// ([`Lighting::bin`](crate::cluster::Lighting::bin)).
    pub(crate) lights: u64,
    /// The address of the materials table, by index, or 0 before any is added.
    pub(crate) materials: u64,
    /// Where lit shading sees from: the camera and 1, or under orthographic the way back and 0. The
    /// way to the eye from `p` is `eye.xyz - p * eye.w`.
    pub(crate) eye: Vec4,
    /// The sky and its prefiltered light ([`SkyData`](crate::sky::SkyData)).
    pub(crate) sky: crate::sky::SkyData,
    /// The shadow-casting light's shadows, if any ([`ShadowData`](crate::shadow::ShadowData)).
    pub(crate) shadows: crate::shadow::ShadowData,
    /// The clusters lights are binned into ([`ClusterData`](crate::cluster::ClusterData)).
    pub(crate) clusters: crate::cluster::ClusterData,
    /// The bindless slot of the view's ambient occlusion
    /// ([`AmbientOcclusion`](crate::AmbientOcclusion)). 0 for none, read as 1. Every pass except
    /// the view's shading has none.
    pub(crate) ambient_occlusion: u32,
    /// What lit shading returns in place of light, by [`Channel::index`](crate::Channel::index); 0
    /// for light.
    pub(crate) view_mode: u32,
    /// The view's height fog ([`FogData`](crate::fog::FogData)).
    pub(crate) fog: crate::fog::FogData,
    /// The atmosphere's haze ([`AerialData`](crate::atmosphere::AerialData)).
    pub(crate) aerial: crate::atmosphere::AerialData,
    /// The game's view's reflections ([`ReflectionData`](crate::reflections::ReflectionData)). None
    /// except in the passes shading the view.
    pub(crate) reflections: crate::reflections::ReflectionData,
    /// What textures' levels are biased by: the log2 of
    /// [`mip_scale`](crate::upscale::mip_scale). 0 on the canvas.
    pub(crate) mip_bias: f32,
    /// How far kept sprites are on their way, 0 to 1 ([`Draws::set_kept_alpha`]).
    pub(crate) alpha: f32,
    /// Under TAA, 1 more than which of 64 frames' noise turns the sky's specular taps in the view's
    /// shading (`shaders/shading.slang`'s `sky_lobe`). 0 without TAA, and in every other pass: the
    /// sky's specular is then the split sum's.
    pub(crate) sky_noise: u32,
    /// Where each of `shadows`' cascades' boxes is in its map
    /// ([`Cascades::places`](crate::shadow::Cascades::places)).
    pub(crate) shadow_places: [Vec4; crate::shadow::MAPS],
    /// The address of GGX's tables ([`CoatTables`](crate::ggx_coat::CoatTables)).
    pub(crate) coat: u64,
    /// The sky's cube, each level averaging the one before, as the view's shading samples it, and
    /// its texels a side at its first level ([`SkyLit::radiance`](crate::sky::SkyLit::radiance)).
    /// 0 without a sky, and in every other pass.
    pub(crate) radiance: u32,
    pub(crate) radiance_size: u32,
    /// What glass reads of the view behind it ([`BehindData`](crate::behind::BehindData)). None
    /// except in the pass drawing glass.
    pub(crate) behind: crate::behind::BehindData,
    /// Where what blends splits at the view's nearest glass
    /// ([`SplitData`](crate::behind::SplitData)). None except in the two passes drawing it apart.
    pub(crate) split: crate::behind::SplitData,
    /// Bounce light's probes ([`ProbesData`](crate::bounce_light::ProbesData)). All zeros without
    /// bounce light, and in passes that don't shade the view or trace probe rays.
    pub(crate) probes: crate::bounce_light::ProbesData,
    /// The reflections' plane-distance pyramid
    /// ([`ReflectionPlanesData`](crate::reflections::ReflectionPlanesData)). All zeros without
    /// reflections, and in passes that don't shade the view.
    pub(crate) reflection_planes: crate::reflections::ReflectionPlanesData,
    /// Cosine and sine of an image sky's rotation about +Y (`[1.0, 0.0]` when unturned or under an
    /// atmosphere), for turning world directions into the unturned sky cube.
    pub(crate) sky_turn: [f32; 2],
    /// 1 under TAA when the unjittered camera moved from the last resolved frame (or has none yet),
    /// 0 otherwise. Static tracked glass omits TAA reactive coverage while 0.
    pub(crate) camera_moved: u32,
    /// Filter a flat tile layer in the view, where neither TAA nor scene lights shade its edges.
    pub(crate) filter_tiles: u32,
    /// Address of the frame's lamps' [tiles](crate::lamps::GpuFace). 0 without any, where no
    /// light's `shadow` names one.
    pub(crate) lamps: u64,
    /// The lamps' atlases, still then moving, in the bindless set, in passes that sample them.
    pub(crate) lamp_maps: [u32; 2],
    /// The atlases' texels a side.
    pub(crate) lamp_size: f32,
    /// World units a pixel of the view spans at one unit ahead of it under perspective, or
    /// anywhere without.
    pub(crate) lamp_pixel: f32,
    /// What glass finds past what `behind` holds ([`GlassData`](crate::behind::GlassData)). None
    /// except in the pass drawing glass.
    pub(crate) glass: crate::behind::GlassData,
    /// The pixels drawn per pixel the view shows, each way
    /// ([`mip_scale`](crate::upscale::mip_scale)). 1 on the canvas.
    pub(crate) drawn_scale: f32,
    /// The exposure an emission of 1 shows as 1 at
    /// ([`RenderData::emission_luminance`](crate::RenderData::emission_luminance)).
    pub(crate) emission_exposure: f32,
    /// What an emission of 1 shows as: `exposure` over it.
    pub(crate) emission_shown: f32,
    /// The image of the sky's shares of the view's bounce light, bindless ([`Plan::sky_shares`]).
    ///
    /// [`Plan::sky_shares`]: crate::bounce_light::Plan::sky_shares
    pub(crate) sky_shares: u32,
}

const _: () = {
    assert!(offset_of!(FrameData, lights) == 24);
    assert!(offset_of!(FrameData, materials) == 32);
    assert!(offset_of!(FrameData, eye) == 40);
    assert!(offset_of!(FrameData, sky) == 56);
    assert!(offset_of!(FrameData, shadows) == 80);
    assert!(offset_of!(FrameData, clusters) == 336);
    assert!(offset_of!(FrameData, fog) == 448);
    assert!(offset_of!(FrameData, aerial) == 608);
    assert!(offset_of!(FrameData, reflections) == 680);
    assert!(offset_of!(FrameData, shadow_places) == 704);
    assert!(offset_of!(FrameData, coat) == 784);
    assert!(offset_of!(FrameData, behind) == 800);
    assert!(offset_of!(FrameData, split) == 912);
    assert!(offset_of!(FrameData, probes) == 920);
    assert!(offset_of!(FrameData, reflection_planes) == 1064);
    assert!(offset_of!(FrameData, sky_turn) == 1088);
    assert!(offset_of!(FrameData, camera_moved) == 1096);
    assert!(offset_of!(FrameData, filter_tiles) == 1100);
    assert!(offset_of!(FrameData, lamps) == 1104);
    assert!(offset_of!(FrameData, lamp_maps) == 1112);
    assert!(offset_of!(FrameData, glass) == 1128);
    assert!(offset_of!(FrameData, drawn_scale) == 1144);
    assert!(offset_of!(FrameData, emission_exposure) == 1148);
    assert!(size_of::<FrameData>() == 1160);
};

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Mat4, Quat, Vec3};

    use super::*;
    use crate::{Lod, Projection, Viewpoint};

    fn unit_lods(radius: f32) -> Lods {
        Lods {
            levels: vec![Lod {
                start: 0,
                count: 6,
                error: 0.0,
            }],
            center: Vec3::ZERO,
            radius,
        }
    }

    #[test]
    fn tri_screen_area_handles_scale_straddle_behind_and_ortho() {
        let persp = Viewpoint {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: std::f32::consts::FRAC_PI_2,
                near: 0.1,
            },
        };
        let vp = persp.view_projection(1.0);
        // 90 deg FOV on 1000x1000 => pixels_per_unit == 500.
        let lod_view = LodView::new(&vp, [1000, 1000]);
        let lods = unit_lods(1.0);

        // Non-uniform scale (4, 0.5, 2): largest two column lengths are 4 and 2 => area_scale = 8.
        let ahead = Mat4::from_translation(Vec3::new(0.0, 0.0, -10.0))
            * Mat4::from_scale(Vec3::new(4.0, 0.5, 2.0));
        let area = lod_view.tri_screen_area(&lods, 0.5, &ahead);
        let scale = 500.0_f32 / 10.0;
        let expected = 0.5 * 8.0 * scale * scale;
        assert!((area - expected).abs() < 1e-2, "{area} vs {expected}");

        // Straddling the camera plane: centered at origin with radius 20 => w = 0, extent = 20,
        // d = max(0, 0.25 * 20, 0.1) = 5.
        let straddle_lods = unit_lods(20.0);
        let straddle = lod_view.tri_screen_area(&straddle_lods, 1.0, &Mat4::IDENTITY);
        let scale = 500.0_f32 / 5.0;
        let expected = 1.0 * scale * scale;
        assert!(
            (straddle - expected).abs() < 1e-1,
            "{straddle} vs {expected}"
        );

        // Wholly behind the camera: w = -5, extent = 1 => w + extent = -4 <= 0 => 0.
        let behind = Mat4::from_translation(Vec3::new(0.0, 0.0, 5.0));
        assert_eq!(lod_view.tri_screen_area(&lods, 1.0, &behind), 0.0);

        // Orthographic view: w = 1, w_slope = 0 => d = 1, independent of Z distance.
        let ortho = Viewpoint {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            projection: Projection::Orthographic {
                height: 10.0,
                near: -10.0,
                far: 10.0,
            },
        };
        let ortho_view = LodView::new(&ortho.view_projection(1.0), [1000, 1000]);
        // pixels_per_unit = 1000 / 10 = 100.
        let ortho_area = ortho_view.tri_screen_area(
            &lods,
            0.5,
            &Mat4::from_translation(Vec3::new(0.0, 0.0, -50.0)),
        );
        let expected = 0.5 * 100.0 * 100.0;
        assert!(
            (ortho_area - expected).abs() < 1e-2,
            "{ortho_area} vs {expected}"
        );
    }
}
