//! What casts shadows, as a renderer's kept shadow maps take it: what holds still, what moves, and
//! what of each changed since the frame the maps hold
//! ([`Cache::plan`](crate::shadow::Cache::plan)).
//!
//! A caster is an instance of a drawable mesh whose shader writes depth. Its sphere is its mesh's,
//! placed by its transform, as the culling takes it.
//!
//! These move. A frame draws them over a copy of the maps of what holds still:
//!
//! - A scene's instance set or changed within [`STILL_AFTER`] frames
//!   ([`Kept::settle`](super::scene::Kept::settle)).
//! - Every instance of a skinned mesh. It's drawn again when its joints move, come or go
//!   ([`Draws::skins`]).
//! - Every instance drawn by a shader other than the engine's opaque and masked model shaders. It's
//!   drawn again each frame, because a game's shader may move its vertices by the frame's time or
//!   camera.
//!
//! The rest hold still, and these change what holds still:
//!
//! - A scene's instance that held still and is set again, changed or removed, where it was. One
//!   that comes to hold still, where it is.
//! - A draw that differs from the draw in its place in the frame the maps hold, where it was and
//!   where it is. The draws' own instances never move: each frame makes them anew.
//! - A caster cut out by its material's alpha, whose material changed or whose texture's pixels
//!   were written since the frame the maps hold, where it is.
//! - A multi-level caster whose main-view LOD level differs from the frame the maps hold, where it
//!   is: its shadow tiles hold the earlier level and must redraw so a finer cached caster never
//!   self-shadows a coarser receiver.
//!
//! The scene's spheres stay until a frame draws its shadows, so a frame that isn't submitted loses
//! none. Past [`MOST`] spheres of a kind, or with a caster of no bounds among them, anything may
//! have changed, and a frame draws its maps afresh.

use std::ops::Range;

use gg_core::math::{Mat4, Vec2, Vec4};
use gg_gpu::Faces;

use super::cull::casting_shader;
use super::draw::LodView;
use super::{GpuMesh, GpuShader, Held, MeshPass, scene};
use crate::draws::Run;
use crate::shadow::Moved;
use crate::{Draws, Uploads, model};

/// The frames a scene's instance holds still for before the shadow maps take it as still:
/// `STILL_AFTER` in `shaders/gather.slang`.
///
/// Taking it in costs drawing the maps' tiles under it again, with all that holds still there, and
/// so does letting it go once it moves. So an instance set every few frames, as by a simulation
/// that ticks slower than frames are drawn, stays out between.
pub(crate) const STILL_AFTER: u64 = 32;

/// The most spheres of a kind a frame's shadows are redrawn by. Marking each sphere's tiles in
/// four maps costs about a microsecond, and a frame with more moving redraws most of its maps
/// anyway.
const MOST: usize = 4096;

/// The most instances among a frame's draws that are compared with the last frame's, 64 bytes
/// each. Past it, the draws count as changed.
const MOST_COMPARED: usize = 16_384;

/// How much of a run moves: `Run::moving` in `shaders/runs.slang`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Moves {
    /// None of its instances.
    #[default]
    None = 0,
    /// Those of the scene's whose records changed within [`STILL_AFTER`] frames.
    Some = 1,
    /// All of them.
    All = 2,
}

/// What casts, as the kept maps take it: what changed since the frame they hold, and what moves.
#[derive(Default)]
pub(crate) struct Casters {
    /// World spheres, center and radius, round what holds still and came or went. The scene's,
    /// then the draws' of the frame last asked about.
    still: Vec<Vec4>,
    /// Likewise round what holds still and changed only its level of detail, and whether they had
    /// no room for all.
    levels: Vec<Vec4>,
    every_level: bool,
    /// Likewise round what moves and came, went or moved: where it was and where it is.
    moved: Vec<Vec4>,
    /// How many of `still` and of `moved` are the scene's.
    scene: [usize; 2],
    /// Round all that moves, in the frame last asked about.
    movers: Vec<Vec4>,
    /// Whether the scene changed past what the lists hold, or by something of no bounds.
    scene_all: bool,
    /// The draws that cast in the frame the maps hold.
    last: Last,
    /// By mesh handle, a bit each: the meshes whose joints moved, came or went.
    posed: Vec<u64>,
    /// The materials that changed, or whose base color's pixels did, since the frame the maps
    /// hold: their handles, sorted.
    read: Vec<u32>,
    /// How much of each of the scene's runs moves, in the frame last asked about. Empty where
    /// anything may have changed. The next field holds the draws' runs', likewise.
    scene_runs: Vec<Moves>,
    runs: Vec<Moves>,
}

/// A frame's draws that cast, and its skins.
#[derive(Default)]
struct Last {
    /// Whether it holds a frame's: not before any, nor of a frame with more than
    /// [`MOST_COMPARED`] instances, nor of one that left a skin unposed.
    known: bool,
    /// The unjittered main-view LOD basis of the frame the maps hold.
    lod: LodView,
    runs: Vec<LastRun>,
    transforms: Vec<Mat4>,
    params: Vec<u8>,
    /// Each skinned mesh and its joints' range in `joints`.
    skins: Vec<(u32, Range<usize>)>,
    joints: Vec<Mat4>,
}

/// A run that cast: what [`Run`] holds of it, its ranges in [`Last`]'s arrays.
#[derive(Clone, Debug, PartialEq)]
struct LastRun {
    mesh: u32,
    shader: u32,
    faces: Faces,
    clip: Option<[Vec2; 2]>,
    instances: Range<usize>,
    params: Range<usize>,
}

/// The most a transform stretches any way, as `stretch` in `shaders/culling.slang` bounds it.
fn stretch(transform: &Mat4) -> f32 {
    let [x, y, z] = [transform.x_axis, transform.y_axis, transform.z_axis].map(Vec4::truncate);
    let (xy, xz, yz) = (x.dot(y).abs(), x.dot(z).abs(), y.dot(z).abs());
    let rows = [x.dot(x) + xy + xz, y.dot(y) + xy + yz, z.dot(z) + xz + yz];
    rows.into_iter().fold(0.0, f32::max).sqrt()
}

/// The world sphere round drawable mesh `mesh` of `meshes` placed by `transform`, as the culling
/// takes it. `None` for a mesh that isn't drawable, which casts nothing.
pub(super) fn sphere_of(meshes: &[Held<GpuMesh>], mesh: u32, transform: &Mat4) -> Option<Vec4> {
    let lods = &meshes.get(mesh as usize)?.ready()?.lods;
    let center = transform.transform_point3(lods.center);
    Some(center.extend(lods.radius * stretch(transform)))
}

/// A renderer's meshes and shaders, by handle.
pub(super) type Registered<'a> = (&'a [Held<GpuMesh>], &'a [Option<GpuShader>]);

/// Whether every instance of `mesh` drawn by `shader` moves: a game's shader may move its vertices,
/// and a skinned mesh's joints move them. `None` for a shader that casts nothing.
pub(super) fn moves_whole(
    (meshes, shaders): Registered<'_>,
    mesh: u32,
    shader: u32,
) -> Option<bool> {
    let shader = casting_shader(shaders, shader)?;
    let mesh = meshes.get(mesh as usize).and_then(Held::ready);
    Some(!shader.has_meshlets || mesh.is_some_and(|mesh| mesh.skinned.is_some()))
}

/// The material a model's draw of parameters `params` names, by its handle.
pub(super) fn material_of(params: &[u8]) -> u32 {
    let handle = params
        .first_chunk()
        .expect("a model's draw names its material");
    u32::from_ne_bytes(*handle)
}

/// Adds `sphere` to `list`. Returns whether it has bounds and room.
fn add(list: &mut Vec<Vec4>, sphere: Vec4) -> bool {
    if list.len() >= MOST || !sphere.is_finite() {
        return false;
    }
    list.push(sphere);
    true
}

/// Whether draw `i` of `draws`, in its `run`, is draw `j` of the last frame's, in that frame's
/// `was`: the same transform and parameters, bit for bit.
fn same_draw(
    (draws, run, i): (&Draws, &Run, usize),
    (last, was, j): (&Last, &LastRun, usize),
) -> bool {
    // The bytes of parameters each run's draws take.
    let each = |params: &Range<usize>, instances: &Range<usize>| {
        params.len().checked_div(instances.len()).unwrap_or(0)
    };
    let (now, before) = (
        each(&run.params, &run.instances),
        each(&was.params, &was.instances),
    );
    let params = &draws.params[run.params.clone()][(i - run.instances.start) * now..][..now];
    let params_before =
        &last.params[was.params.clone()][(j - was.instances.start) * before..][..before];
    let bits = |transform: &Mat4| transform.to_cols_array().map(f32::to_bits);
    bits(&draws.transforms[i]) == bits(&last.transforms[j]) && params == params_before
}

impl Casters {
    /// Notes a scene's instance that came, went or changed, or that every one may have.
    pub(super) fn scene_moved(&mut self, registered: Registered<'_>, moved: scene::Moved<'_>) {
        if self.scene_all {
            return;
        }
        let scene::Moved::One {
            mesh,
            shader,
            transform,
            still,
            ..
        } = moved
        else {
            self.scene_all = true;
            return;
        };
        let Some(whole) = moves_whole(registered, mesh, shader) else {
            return;
        };
        // What moves whole was never among what holds still.
        self.add_scene(registered, !still || whole, mesh, transform);
    }

    /// Notes a scene's instance that comes to hold still: one of `mesh`, drawn by `shader`, at
    /// `transform`.
    pub(super) fn scene_settled(
        &mut self,
        registered: Registered<'_>,
        mesh: u32,
        shader: u32,
        transform: &[f32; 16],
    ) {
        // What moves whole goes on moving.
        if !self.scene_all && moves_whole(registered, mesh, shader) == Some(false) {
            self.add_scene(registered, false, mesh, transform);
        }
    }

    /// Adds the sphere round `mesh` at `transform` to the scene's spheres: to those round what
    /// moves if `moves`, else to those round what holds still.
    fn add_scene(
        &mut self,
        (meshes, _): Registered<'_>,
        moves: bool,
        mesh: u32,
        transform: &[f32; 16],
    ) {
        let Some(sphere) = sphere_of(meshes, mesh, &Mat4::from_cols_array(transform)) else {
            return;
        };
        let (list, scene) = if moves {
            (&mut self.moved, &mut self.scene[1])
        } else {
            (&mut self.still, &mut self.scene[0])
        };
        // The draws' spheres of a frame asked about earlier give way.
        list.truncate(*scene);
        if !add(list, sphere) {
            self.scene_all = true;
            return;
        }
        *scene += 1;
    }

    /// Adds `sphere` to the spheres round what moves and changed if `moves`, else to those round
    /// what holds still and did. Returns whether it has bounds and room.
    fn changed(&mut self, moves: bool, sphere: Vec4) -> bool {
        add(
            if moves {
                &mut self.moved
            } else {
                &mut self.still
            },
            sphere,
        )
    }

    /// How much of a run moves, as [`MeshPass::casters_moved`] last found: the scene's run `run`
    /// if `scene`, else the draws'. None of it where anything may have changed.
    pub(super) fn moves(&self, scene: bool, run: usize) -> Moves {
        let runs = if scene { &self.scene_runs } else { &self.runs };
        runs.get(run).copied().unwrap_or_default()
    }

    /// Whether a model's draw of parameters `params` is cut out by a material that changed.
    fn recut(&self, params: &[u8]) -> bool {
        !self.read.is_empty() && self.read.binary_search(&material_of(params)).is_ok()
    }

    /// Whether mesh `mesh`'s joints moved, came or went.
    fn posed(&self, mesh: u32) -> bool {
        (self.posed.get(mesh as usize / 64)).is_some_and(|word| word >> (mesh % 64) & 1 == 1)
    }
}

impl MeshPass {
    /// Notes the materials that `uploads` change, and those whose base color's pixels they write or
    /// the frame may have streamed: what a cut-out shadow reads.
    pub(crate) fn casters_read(&mut self, uploads: &Uploads) {
        let mut read = std::mem::take(&mut self.casters.read);
        let before = read.len();
        read.extend(uploads.materials.iter().map(|change| match change {
            model::Change::Set(handle, _) | model::Change::Removed(handle) => *handle,
        }));
        let written = |texture| {
            let mut writes = uploads.writes.iter();
            writes.any(|write| !write.data && write.index == texture)
        };
        let arriving = self.arriving();
        if arriving > 0 || uploads.writes.iter().any(|write| !write.data) {
            let materials = self.materials.entries();
            read.extend(materials.filter_map(|(handle, entry)| {
                let texture = entry.color_texture();
                (written(texture) || self.arrives(texture, arriving)).then_some(handle)
            }));
        }
        if read.len() > before {
            read.sort_unstable();
            read.dedup();
        }
        self.casters.read = read;
    }

    /// What casts and changed since the frame whose shadows the maps keep, and what moves, for a
    /// frame that draws `draws` under main-view LOD basis `lod`. `None` if anything may have
    /// changed.
    ///
    /// It also finds how much of each run moves, for the frame's culling and its draws
    /// ([`Casters::moves`]).
    pub(crate) fn casters_moved(&mut self, draws: &Draws, lod: LodView) -> Option<Moved<'_>> {
        let _zone = gg_core::zone!();
        let found = self.find_moved(draws, lod);
        let casters = &mut self.casters;
        if found.is_none() {
            casters.scene_runs.clear();
            casters.runs.clear();
            return None;
        }
        Some(Moved {
            still: &casters.still,
            levels: &casters.levels,
            every_level: casters.every_level,
            moved: &casters.moved,
            movers: &casters.movers,
        })
    }

    /// Fills the casters' spheres and runs for a frame that draws `draws`. `None` if anything may
    /// have changed, which leaves them part filled.
    fn find_moved(&mut self, draws: &Draws, lod: LodView) -> Option<()> {
        let registered = (self.meshes.as_slice(), self.shaders.as_slice());
        let (meshes, shaders) = registered;
        let (casters, scene) = (&mut self.casters, &self.scene);
        casters.still.truncate(casters.scene[0]);
        casters.moved.truncate(casters.scene[1]);
        casters.movers.clear();
        casters.levels.clear();
        casters.every_level = false;
        casters.scene_runs.clear();
        casters.runs.clear();
        if casters.scene_all || !casters.last.known {
            return None;
        }
        // The meshes whose joints differ from the last frame's, skin by skin. Skins out of step
        // count as moved.
        casters.posed.clear();
        casters.posed.resize(meshes.len().div_ceil(64), 0);
        let last = &casters.last;
        let skins = draws.skins.len().max(last.skins.len());
        for i in 0..skins {
            let now =
                (draws.skins.get(i)).map(|(mesh, joints)| (*mesh, &draws.joints[joints.clone()]));
            let was =
                (last.skins.get(i)).map(|(mesh, joints)| (*mesh, &last.joints[joints.clone()]));
            let same = now.zip(was).is_some_and(|(now, was)| {
                now.0 == was.0
                    && bytemuck::cast_slice::<_, u8>(now.1) == bytemuck::cast_slice::<_, u8>(was.1)
            });
            if same {
                continue;
            }
            for (mesh, _) in [now, was].into_iter().flatten() {
                if let Some(word) = casters.posed.get_mut(mesh as usize / 64) {
                    *word |= 1 << (mesh % 64);
                }
            }
        }
        // Whether every instance of a run is drawn again this frame: its shader may move its
        // vertices, or its joints moved.
        let anew = |casters: &Casters, mesh: u32, shader: u32| {
            let moves = |shader: &GpuShader| !shader.has_meshlets;
            casting_shader(shaders, shader).is_some_and(moves) || casters.posed(mesh)
        };
        // Whether a run's shader cuts its draws out by their materials.
        let cuts = |casters: &Casters, shader: u32| {
            !casters.read.is_empty() && casting_shader(shaders, shader).is_some_and(|s| s.masked)
        };
        // The scene's runs that move whole.
        casters.scene_runs.resize(scene.runs().len(), Moves::None);
        for (index, run) in scene.runs().iter().enumerate() {
            if moves_whole(registered, run.mesh, run.shader) != Some(true) {
                continue;
            }
            casters.scene_runs[index] = Moves::All;
            let anew = anew(casters, run.mesh, run.shader);
            for transform in scene.transforms(run) {
                let Some(sphere) = sphere_of(meshes, run.mesh, &transform) else {
                    continue;
                };
                if !add(&mut casters.movers, sphere) || (anew && !casters.changed(true, sphere)) {
                    return None;
                }
            }
        }
        // Its other instances that move.
        for (index, transform) in scene.moving() {
            let run = &scene.runs()[index];
            let casts = casting_shader(shaders, run.shader).is_some();
            if casters.scene_runs[index] == Moves::All || !casts {
                continue;
            }
            let Some(sphere) = sphere_of(meshes, run.mesh, &transform) else {
                continue;
            };
            casters.scene_runs[index] = Moves::Some;
            if !add(&mut casters.movers, sphere) {
                return None;
            }
        }
        // Those cut out by a material that changed.
        for (index, run) in scene.runs().iter().enumerate() {
            if !cuts(casters, run.shader) {
                continue;
            }
            let whole = casters.scene_runs[index] == Moves::All;
            for &slot in scene.slots(run) {
                let (transform, params) = scene.instance(slot);
                if casters.recut(params)
                    && let Some(sphere) = sphere_of(meshes, run.mesh, &transform)
                    && !casters.changed(whole || scene.slot_moves(slot), sphere)
                {
                    return None;
                }
            }
        }
        // Multi-level scene casters whose main-view LOD level changed since the frame the maps
        // hold: redraw only their tiles so a finer cached caster never self-shadows a coarser
        // receiver. Single-level runs skip in O(1), and an unchanged view skips all of them.
        let lod_changed = casters.last.lod != lod;
        if lod_changed {
            for (index, run) in scene.runs().iter().enumerate() {
                if casting_shader(shaders, run.shader).is_none() {
                    continue;
                }
                let Some(lods) = meshes
                    .get(run.mesh as usize)
                    .and_then(Held::ready)
                    .map(|mesh| &mesh.lods)
                    .filter(|lods| lods.levels.len() > 1)
                else {
                    continue;
                };
                let whole = casters.scene_runs[index] == Moves::All;
                if whole && anew(casters, run.mesh, run.shader) {
                    continue;
                }
                for (transform, moving) in scene.transforms_moving(run) {
                    if lod.level(lods, &transform) == casters.last.lod.level(lods, &transform) {
                        continue;
                    }
                    let center = transform.transform_point3(lods.center);
                    let sphere = center.extend(lods.radius * stretch(&transform));
                    if whole || moving {
                        if !casters.changed(true, sphere) {
                            return None;
                        }
                    } else if !add(&mut casters.levels, sphere) {
                        casters.every_level = true;
                    }
                }
            }
        }
        // The draws that cast, run by run beside the last frame's. Where a run is of the mesh and
        // shader of the run in its place, only the draws that differ changed: those between the
        // draws that open both runs alike and the draws that close both alike. So a draw that
        // comes or goes changes nothing else. Any other run changed whole, with the run in its
        // place. A run that moves whole is among what moves, and the rest among what holds still.
        casters.runs.resize(draws.runs.len(), Moves::None);
        let mut runs = draws.runs.iter().enumerate();
        let mut was = 0;
        loop {
            let now = runs.find_map(|(index, run)| {
                Some((index, run, moves_whole(registered, run.mesh, run.shader)?))
            });
            let last = casters.last.runs.get(was).cloned();
            was += 1;
            if now.is_none() && last.is_none() {
                break;
            }
            let moves = now.is_some_and(|(_, _, whole)| whole);
            let moved = (last.as_ref())
                .is_some_and(|last| moves_whole(registered, last.mesh, last.shader) == Some(true));
            if let Some((index, run, true)) = now {
                casters.runs[index] = Moves::All;
                for transform in &draws.transforms[run.instances.clone()] {
                    let sphere = sphere_of(meshes, run.mesh, transform);
                    if sphere.is_some_and(|sphere| !add(&mut casters.movers, sphere)) {
                        return None;
                    }
                }
            }
            // The draws of each run that changed: all, until some are found alike.
            let mut new = now.map_or(0..0, |(_, run, _)| run.instances.clone());
            let mut old = (last.as_ref()).map_or(0..0, |last| last.instances.clone());
            let alike = now.zip(last.as_ref()).filter(|((_, run, _), last)| {
                !anew(casters, run.mesh, run.shader)
                    && (run.mesh, run.shader, run.faces, run.clip)
                        == (last.mesh, last.shader, last.faces, last.clip)
            });
            if let Some(((_, run, _), last)) = alike {
                let lods = meshes
                    .get(run.mesh as usize)
                    .and_then(Held::ready)
                    .map(|mesh| &mesh.lods)
                    .filter(|lods| lod_changed && lods.levels.len() > 1);
                let cut = cuts(casters, run.shader);
                let each = run.params.len() / run.instances.len().max(1);
                let recut = |casters: &Casters, i: usize| {
                    cut && casters
                        .recut(&draws.params[run.params.start + (i - run.instances.start) * each..])
                };
                let same = |casters: &Casters, i: usize, j: usize| {
                    same_draw((draws, run, i), (&casters.last, last, j))
                        && !recut(casters, i)
                        && lods.is_none_or(|lods| {
                            lod.level(lods, &draws.transforms[i])
                                == casters.last.lod.level(lods, &draws.transforms[i])
                        })
                };
                while !new.is_empty() && !old.is_empty() && same(casters, new.start, old.start) {
                    (new.start, old.start) = (new.start + 1, old.start + 1);
                }
                while !new.is_empty() && !old.is_empty() && same(casters, new.end - 1, old.end - 1)
                {
                    (new.end, old.end) = (new.end - 1, old.end - 1);
                }
                // As many between on both sides: each draw is beside the one in its place.
                if new.len() == old.len() {
                    for (i, j) in new.clone().zip(old.clone()) {
                        if same(casters, i, j) {
                            continue;
                        }
                        let (now_at, was_at) = (draws.transforms[i], casters.last.transforms[j]);
                        let sphere = sphere_of(meshes, run.mesh, &now_at);
                        // Only its level differs.
                        if !moves
                            && !recut(casters, i)
                            && same_draw((draws, run, i), (&casters.last, last, j))
                        {
                            if sphere.is_some_and(|sphere| !add(&mut casters.levels, sphere)) {
                                casters.every_level = true;
                            }
                            continue;
                        }
                        if sphere.is_some_and(|sphere| !casters.changed(moves, sphere)) {
                            return None;
                        }
                        if now_at.to_cols_array().map(f32::to_bits)
                            != was_at.to_cols_array().map(f32::to_bits)
                        {
                            let sphere = sphere_of(meshes, run.mesh, &was_at);
                            if sphere.is_some_and(|sphere| !casters.changed(moves, sphere)) {
                                return None;
                            }
                        }
                    }
                    (new, old) = (0..0, 0..0);
                }
            }
            if let Some((_, run, _)) = now {
                for transform in &draws.transforms[new] {
                    let sphere = sphere_of(meshes, run.mesh, transform);
                    if sphere.is_some_and(|sphere| !casters.changed(moves, sphere)) {
                        return None;
                    }
                }
            }
            if let Some(last) = last {
                for i in old {
                    let transform = casters.last.transforms[i];
                    let sphere = sphere_of(meshes, last.mesh, &transform);
                    if sphere.is_some_and(|sphere| !casters.changed(moved, sphere)) {
                        return None;
                    }
                }
            }
        }
        Some(())
    }

    /// Notes that a submitted frame drew `draws`' shadows and the scene's: the maps hold them.
    ///
    /// A frame draws a skinned mesh as bound if the mesh arrived in it, or past the skins'
    /// budget. Such a mesh moves without its joints moving once a later frame poses it, so until
    /// a frame poses every skin, anything may have changed.
    pub(crate) fn casters_drawn(&mut self, draws: &Draws, lod: LodView) {
        let skins = (draws.skins.iter()).filter(|(mesh, _)| self.skinned_mesh(*mesh).is_some());
        let posed = skins.count() == self.skinned_set.len();
        let shaders = self.shaders.as_slice();
        let casters = &mut self.casters;
        casters.still.clear();
        casters.moved.clear();
        casters.read.clear();
        (casters.scene, casters.scene_all) = ([0; 2], false);
        let last = &mut casters.last;
        last.runs.clear();
        last.transforms.clear();
        last.params.clear();
        last.skins.clear();
        last.joints.clear();
        last.lod = lod;
        last.known = posed;
        if !posed {
            return;
        }
        for run in &draws.runs {
            if casting_shader(shaders, run.shader).is_none() {
                continue;
            }
            if last.transforms.len() + run.instances.len() > MOST_COMPARED {
                last.known = false;
                return;
            }
            let (instances, params) = (last.transforms.len(), last.params.len());
            (last.transforms).extend_from_slice(&draws.transforms[run.instances.clone()]);
            (last.params).extend_from_slice(&draws.params[run.params.clone()]);
            last.runs.push(LastRun {
                mesh: run.mesh,
                shader: run.shader,
                faces: run.faces,
                clip: run.clip,
                instances: instances..last.transforms.len(),
                params: params..last.params.len(),
            });
        }
        for (mesh, joints) in &draws.skins {
            let start = last.joints.len();
            last.joints.extend_from_slice(&draws.joints[joints.clone()]);
            last.skins.push((*mesh, start..last.joints.len()));
        }
    }

    /// Notes that the maps hold no frame's shadows. Until one draws them, anything may have
    /// changed.
    pub(crate) fn casters_forgotten(&mut self) {
        let casters = &mut self.casters;
        casters.still.clear();
        casters.moved.clear();
        casters.read.clear();
        (casters.scene, casters.scene_all) = ([0; 2], false);
        casters.last.known = false;
    }
}
