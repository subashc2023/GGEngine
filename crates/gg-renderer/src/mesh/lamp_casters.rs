//! What casts into the lamps' tiles ([`crate::lamps`]), found on the CPU.
//!
//! The cascades' casters are culled on the GPU, a view a map, and each of a view's runs is a draw
//! whether or not it keeps any. A lamp's tile sees few of a scene's casters, and a frame may draw
//! dozens of tiles or none. So the CPU finds each tile's casters, when a tile is drawn: a draw per
//! run and level that has some, and no work for the GPU's culling.
//!
//! A caster draws at the coarsest level whose error spans at most [`ERROR_TEXELS`] of its tile's
//! texels, whatever the view draws it at. So a view that moves changes no tile.

use gg_core::Result;
use gg_core::math::{Mat4, Vec4};
use gg_gpu::{Faces, Frame, Pass};

use super::casters::{material_of, moves_whole, sphere_of};
use super::cull::casting_shader;
use super::draw::LodView;
use super::{Held, MeshPass, Push, Variant};
use crate::Draws;
use crate::lamps::FaceDraw;

/// The share of a tile's texel that a level's error may span.
const ERROR_TEXELS: f32 = 0.5;
/// The least radius of what casts into a tile, in its texels where the caster is.
const LEAST: f32 = 0.5;

/// A caster a frame's tiles may draw.
#[derive(Clone, Copy, Debug)]
struct Caster {
    sphere: Vec4,
    mesh: u32,
    shader: u32,
    from: From,
}

/// Where a caster's transform and parameters are.
#[derive(Clone, Copy, Debug)]
enum From {
    /// The scene's slot.
    Scene(u32),
    /// A draw, and its parameters' first byte.
    Draw(u32, u32),
}

/// Some instances of a mesh at one level, into one tile.
#[derive(Clone, Copy, Debug)]
struct LampDraw {
    /// Its tile among [`Work::still`](crate::lamps::Work::still), or past them
    /// [`Work::moving`](crate::lamps::Work::moving).
    tile: u32,
    mesh: u32,
    shader: u32,
    level: u32,
    /// Its first instance and how many, and their parameters' first byte.
    first: u32,
    count: u32,
    params: u32,
    /// Whether part of any may be inside the light's sphere, so it's cut there.
    cut: bool,
}

/// What casts into the tiles a frame draws of its lamps.
#[derive(Default)]
pub(crate) struct LampCasters {
    /// All that holds still, where the frame draws tiles of it, and all that moves.
    still: Vec<Caster>,
    movers: Vec<Caster>,
    /// The spheres round `movers`.
    spheres: Vec<Vec4>,
    transforms: Vec<Mat4>,
    params: Vec<u8>,
    draws: Vec<LampDraw>,
    /// How many of `draws` are of what holds still, and of the tiles.
    still_draws: usize,
    still_tiles: usize,
}

/// The addresses a frame's lamps' casters were copied to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LampAddresses {
    transforms: u64,
    params: u64,
}

impl LampCasters {
    /// The spheres round all that moves, as [`MeshPass::find_lamp_movers`] last found it.
    pub(crate) fn movers(&self) -> &[Vec4] {
        &self.spheres
    }

    /// The bytes `(total, largest)` that [`LampCasters::upload`] writes.
    pub(crate) fn bytes(&self) -> (u64, u64) {
        let transforms = (size_of_val(self.transforms.as_slice()) as u64).next_multiple_of(16);
        let params = (self.params.len() as u64).next_multiple_of(16);
        (transforms + params, transforms.max(params))
    }

    pub(crate) fn upload(&self, frame: &mut Frame<'_>) -> Result<LampAddresses> {
        let mut address = |bytes: &[u8]| -> Result<u64> {
            Ok(if bytes.is_empty() {
                0
            } else {
                frame.upload(bytes)?.address()
            })
        };
        Ok(LampAddresses {
            transforms: address(bytemuck::cast_slice(&self.transforms))?,
            params: address(&self.params)?,
        })
    }
}

impl MeshPass {
    /// Finds all that moves and casts, for a frame that draws `draws`, as the kept maps take it
    /// ([`super::casters`]).
    pub(crate) fn find_lamp_movers(&mut self, draws: &Draws) {
        let mut casters = std::mem::take(&mut self.lamp_casters);
        casters.movers.clear();
        casters.still.clear();
        let registered = (self.meshes.as_slice(), self.shaders.as_slice());
        let runs = self.scene.runs();
        for run in runs {
            if moves_whole(registered, run.mesh, run.shader) == Some(true) {
                for &slot in self.scene.slots(run) {
                    self.add_scene_caster(&mut casters.movers, run, slot);
                }
            }
        }
        for (run, slot) in self.scene.moving_slots() {
            let run = &runs[run];
            if moves_whole(registered, run.mesh, run.shader) == Some(false) {
                self.add_scene_caster(&mut casters.movers, run, slot);
            }
        }
        self.add_draws(&mut casters.movers, draws, true);
        casters.spheres.clear();
        (casters.spheres).extend(casters.movers.iter().map(|caster| caster.sphere));
        self.lamp_casters = casters;
    }

    /// Finds what casts into `still` of what holds still, and into `moving` of what moves, as
    /// [`MeshPass::find_lamp_movers`] last found it.
    pub(crate) fn find_lamp_casters(
        &mut self,
        draws: &Draws,
        still: &[FaceDraw],
        moving: &[FaceDraw],
    ) {
        let _zone = gg_core::zone!();
        let mut casters = std::mem::take(&mut self.lamp_casters);
        casters.transforms.clear();
        casters.params.clear();
        casters.draws.clear();
        (casters.still_draws, casters.still_tiles) = (0, still.len());
        if !still.is_empty() {
            let registered = (self.meshes.as_slice(), self.shaders.as_slice());
            for run in self.scene.runs() {
                if moves_whole(registered, run.mesh, run.shader) == Some(false) {
                    for &slot in self.scene.slots(run) {
                        if !self.scene.slot_moves(slot) {
                            self.add_scene_caster(&mut casters.still, run, slot);
                        }
                    }
                }
            }
            self.add_draws(&mut casters.still, draws, false);
        }
        if still.is_empty() && moving.is_empty() {
            self.lamp_casters = casters;
            return;
        }
        let params = self.remap_draw_params(draws).as_ptr_range();
        // The draws' parameters, with removed materials' stood in for: `draws`' own bytes, or a
        // copy kept in `self` until the next remap.
        let own = params == draws.params.as_ptr_range();
        for (tile, face) in still.iter().enumerate() {
            self.cast(&mut casters, draws, own, tile, face, false);
        }
        casters.still_draws = casters.draws.len();
        for (tile, face) in moving.iter().enumerate() {
            self.cast(&mut casters, draws, own, still.len() + tile, face, true);
        }
        self.lamp_casters = casters;
    }

    fn add_scene_caster(&self, list: &mut Vec<Caster>, run: &super::scene::SceneRun, slot: u32) {
        let (transform, _) = self.scene.instance(slot);
        if let Some(sphere) = sphere_of(&self.meshes, run.mesh, &transform)
            && sphere.is_finite()
        {
            list.push(Caster {
                sphere,
                mesh: run.mesh,
                shader: run.shader,
                from: From::Scene(slot),
            });
        }
    }

    /// Adds the instances of `draws` that cast to `list`: those that move, or those that hold
    /// still.
    fn add_draws(&self, list: &mut Vec<Caster>, draws: &Draws, moves: bool) {
        let registered = (self.meshes.as_slice(), self.shaders.as_slice());
        for run in &draws.runs {
            if run.particles.is_some()
                || run.slots.is_some()
                || moves_whole(registered, run.mesh, run.shader) != Some(moves)
            {
                continue;
            }
            let size = run.params.len() / run.instances.len().max(1);
            for (i, at) in run.instances.clone().enumerate() {
                if let Some(sphere) = sphere_of(&self.meshes, run.mesh, &draws.transforms[at])
                    && sphere.is_finite()
                {
                    list.push(Caster {
                        sphere,
                        mesh: run.mesh,
                        shader: run.shader,
                        from: From::Draw(at as u32, (run.params.start + i * size) as u32),
                    });
                }
            }
        }
    }

    /// Adds what casts into `face`, the frame's tile `tile`, to `casters`' draws.
    fn cast(
        &self,
        casters: &mut LampCasters,
        draws: &Draws,
        own: bool,
        tile: usize,
        face: &FaceDraw,
        moving: bool,
    ) {
        let draw_params: &[u8] = if own {
            &draws.params
        } else {
            &self.params_scratch
        };
        let lod = LodView::new(&face.clip, [face.side; 2]);
        let coarse = LodView {
            pixels_per_unit: lod.pixels_per_unit / ERROR_TEXELS,
            ..lod
        };
        let [x, y, w] = [0, 1, 3].map(|row| face.clip.row(row));
        let planes = [w + x, w - x, w + y, w - y].map(|side| side / side.truncate().length());
        let light = face.light.truncate();
        let list = if moving {
            &casters.movers
        } else {
            &casters.still
        };
        let mut open: Option<LampDraw> = None;
        for caster in list {
            let sphere = caster.sphere;
            let (center, radius) = (sphere.truncate(), sphere.w);
            let distance = center.distance(light);
            if distance - radius > face.range || distance + radius <= face.light.w {
                continue;
            }
            let at = center.extend(1.0);
            let ahead = w.dot(at);
            if ahead <= -radius || planes.iter().any(|side| side.dot(at) < -radius) {
                continue;
            }
            if radius * lod.pixels_per_unit < LEAST * (ahead + radius) {
                continue;
            }
            let Some(mesh) = (self.meshes.get(caster.mesh as usize)).and_then(Held::ready) else {
                continue;
            };
            let Some(shader) = casting_shader(&self.shaders, caster.shader) else {
                continue;
            };
            let (transform, params) = match caster.from {
                From::Scene(slot) => {
                    let (transform, params) = self.scene.instance(slot);
                    (transform, &params[..shader.params_size])
                }
                From::Draw(at, params) => (
                    draws.transforms[at as usize],
                    &draw_params[params as usize..][..shader.params_size],
                ),
            };
            let level = match mesh.lods.levels.as_slice() {
                [_] => 0,
                _ => coarse.level(&mesh.lods, &transform) as u32,
            };
            let cut = face.light.w > 0.0 && distance - radius < face.light.w;
            let first = casters.transforms.len() as u32;
            casters.transforms.push(transform);
            match &mut open {
                Some(open)
                    if (open.mesh, open.shader, open.level, open.cut)
                        == (caster.mesh, caster.shader, level, cut) =>
                {
                    open.count += 1;
                }
                _ => {
                    casters.draws.extend(open.take());
                    // Each draw's parameters start on 16 bytes, as an upload's do.
                    let start = casters.params.len().next_multiple_of(16);
                    casters.params.resize(start, 0);
                    open = Some(LampDraw {
                        tile: tile as u32,
                        mesh: caster.mesh,
                        shader: caster.shader,
                        level,
                        first,
                        count: 1,
                        params: start as u32,
                        cut,
                    });
                }
            }
            let start = casters.params.len();
            casters.params.extend_from_slice(params);
            // The scene's draws name their materials by handle, and shaders read them by row.
            if shader.model && matches!(caster.from, From::Scene(_)) {
                let row = self.materials.row(material_of(params));
                casters.params[start..][..4].copy_from_slice(&row.to_ne_bytes());
            }
        }
        casters.draws.extend(open);
    }

    /// Draws what casts into `tiles`, those [`MeshPass::find_lamp_casters`] last took as `moving`
    /// or as `still`, each into its place in the pass's target.
    ///
    /// `frame` is a [`FrameData`](super::FrameData)'s address, and `lamps` where the casters are.
    pub(crate) fn draw_lamp_casters(
        &self,
        pass: &mut Pass<'_, '_>,
        frame: u64,
        lamps: LampAddresses,
        tiles: &[FaceDraw],
        moving: bool,
    ) {
        let _zone = gg_core::zone!();
        let casters = &self.lamp_casters;
        let (still, movers) = casters.draws.split_at(casters.still_draws);
        let (draws, before) = if moving {
            (movers, casters.still_tiles)
        } else {
            (still, 0)
        };
        // Both sides of each triangle, as paths traced stop at either: a lamp inside a closed shade
        // sees only the insides of its triangles.
        pass.set_faces(Faces::Both);
        let (mut tile, mut bound) = (None, None);
        for draw in draws {
            let face = &tiles[draw.tile as usize - before];
            let mesh = (self.meshes.get(draw.mesh as usize)).and_then(Held::ready);
            let (Some(mesh), Some(shader)) = (mesh, casting_shader(&self.shaders, draw.shader))
            else {
                continue;
            };
            if tile != Some(draw.tile) {
                pass.set_viewport(face.at, [face.side; 2]);
                tile = Some(draw.tile);
            }
            let variant = if draw.cut && shader.has_meshlets {
                Variant::LampShadow
            } else {
                Variant::Shadow
            };
            if bound != Some((draw.shader, variant)) {
                pass.set_pipeline(self.pipeline(shader, variant));
                bound = Some((draw.shader, variant));
            }
            let transforms = lamps.transforms + u64::from(draw.first) * size_of::<Mat4>() as u64;
            let push = Push {
                clip_from_world: face.clip,
                vertices: self.vertices_address(draw.mesh, mesh),
                transforms,
                // A shadow shows no ID. The vertex shader reads some all the same.
                ids: transforms,
                params: if shader.params_size == 0 {
                    0
                } else {
                    lamps.params + u64::from(draw.params)
                },
                // No shadow's shader reads the view's size. `lamp_main` takes the light's from it,
                // and how far off the tile's axis a texel is.
                view: [face.light.w, face.texel],
                frame,
                meshlets: 0,
                // The tile's middle, for `lamp_main`, or a sprites' draw's count.
                draw: if variant == Variant::LampShadow {
                    let [across, down] = face.at.map(|at| at + face.side / 2);
                    across | down << 16
                } else {
                    draw.count
                },
                previous: 0,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            let lod = mesh.lods.levels[draw.level as usize];
            pass.draw_indexed(&mesh.indices, lod.start, lod.count, 0, draw.count);
        }
    }
}
