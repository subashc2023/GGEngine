//! Models made of shapes that blend: characters, props and ground, from a few lines each.
//!
//! A [`Shape`] is a solid given by its distance function. Shapes join, melt together, cut and
//! repeat, and carry their own paint, surface and bones. [`Model::build`] meshes them, and poses
//! clips. The engine reads `.model` files, Luau that makes these, through it.
//!
//! What's this crate's own, a module each:
//!
//! - `shape`: the solids and what combines them.
//! - `field`: a shape's distances, many points at once, and the least of a shape that a block of
//!   space needs. So a model of hundreds of shapes costs about what a few do.
//! - `noise`: smooth noise, and the patterns that lay blocks, cells and stripes over a surface.
//! - `facets`: solids given in flat faces, boxes with cut edges and turned things with a few sides.
//! - `flat`: a shape of such solids meshed as their faces, which takes the fewest triangles.
//! - `finish`: what color, surface and bones each point of a surface has.
//! - `mesh`: the surface as triangles. Edges stay sharp, and curves are smooth at any step.
//! - `above`: ground as pixels from straight above, asked of the shapes, with no mesh.
//! - `growth`: leaves and blades, which are thinner than a step.
//! - `lot`: ground that goes on past a piece's sides, and sets of pieces that join: a tile map's
//!   grounds, cliffs, ledges and walls.
//! - `extent`: how far a shape reaches, which its box may pass.
//! - `rig`: bones, poses, limbs that reach for a point, and clips.
//! - `check`: what an artist who can't see the model should know: parts that hide, float or are too
//!   thin to show.
//!
//! Space is a model's own: x is its left, y its back and z up, in metres. Its front faces -Y.
//!
//! It uses arithmetic, square roots and libm alone, so a model is the same on every platform. It's
//! a crate of its own so that development builds compile it optimized, as the workspace's
//! `.cargo/config.toml` says.

mod above;
mod check;
mod extent;
mod facets;
mod field;
mod finish;
mod flat;
mod growth;
mod lot;
mod mesh;
mod noise;
mod rig;
mod shape;

pub use above::{Above, Seen};
pub use check::{Finding, GIVEN};
pub use facets::{MOST_FACETS, MOST_SIDES, Shading};
pub use finish::{Coat, Surface};
pub use growth::{Blades, Leaves};
pub use lot::{BuiltSet, Joining, Lot, MOST_PIECES, On, Set, Strewn, toward};
use mesh::Lost;
pub use mesh::Mesh;
pub use noise::{Grain, Noise, Pattern, Pieces};
pub use rig::{Bone, Clip, Key, Named, Pose, RATE, Rig, Shows, Track};
pub use shape::{Axis, MOST_NESTED, Shape, curve, outline_curve};

use std::sync::atomic::{AtomicUsize, Ordering};

use gg_core::math::Vec3;

/// A model as its file describes it.
#[derive(Clone, Debug, Default)]
pub struct Model {
    /// What it's called among a set's pieces, which its place there names otherwise.
    pub name: Option<String>,
    pub parts: Vec<Part>,
    /// The mesh's spacing in metres where a part doesn't say. Detail finer than it is lost, but not walls,
    /// and a part with something thin in it is meshed finer.
    pub step: Option<f32>,
    pub rig: Rig,
    pub clips: Vec<Clip>,
}

/// A piece of a model, meshed by itself.
#[derive(Clone, Debug)]
pub enum Part {
    Solid {
        shape: Shape,
        /// Its own mesh spacing in metres.
        step: Option<f32>,
    },
    Leaves(Leaves),
    Blades(Blades),
}

/// What [`Model::build`] makes.
#[derive(Clone, Debug, Default)]
pub struct Built {
    /// A mesh for each surface of each part, the solids' first.
    pub meshes: Vec<Mesh>,
    /// How many of them are solids'.
    pub(crate) solids: usize,
    pub bones: Vec<Bone>,
    /// Each clip as its bones' places, sampled [`RATE`] times a second.
    pub clips: Vec<Track>,
    /// What to look at, as advice.
    pub findings: Vec<Finding>,
    /// The spacing the parts that don't say were meshed at.
    pub step: f32,
}

/// How fine a mesh is where its model doesn't say.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Fineness {
    /// A 110th of the longest side of what shows of the model, for a game that draws it in 3D.
    #[default]
    Usual,
    /// Steps this many metres apart, such as a sprite's pixels.
    Step(f32),
    /// This many steps along the longest side.
    Across(f32),
}

/// How many steps a model's longest side usually has.
const STEPS: f32 = 110.0;

/// The most it has where its model doesn't say.
const MOST_GIVEN: f32 = 400.0;

/// The most steps along a part's longest side.
const MOST_STEPS: f32 = 1024.0;

impl Model {
    /// Meshes the model and samples its clips.
    ///
    /// `fineness` is for parts and a model that don't say their own.
    ///
    /// # Errors
    ///
    /// - What's wrong, for the artist: an empty or endless part, a bone that isn't there, a step so
    ///   fine that the mesh wouldn't fit.
    pub fn build(&self, fineness: Fineness) -> Result<Built, String> {
        if self.parts.is_empty() {
            return Err("the model has no parts: return a shape, or a table of `parts`".to_owned());
        }
        self.made(fineness, false)
    }

    /// Its bones, and each clip as their places, [`RATE`] times a second. It meshes nothing.
    ///
    /// # Errors
    ///
    /// - What's wrong with a bone or a clip, for the artist.
    pub fn poses(&self) -> Result<(Vec<Bone>, Vec<Track>), String> {
        let bones = self.rig.bones()?;
        let clip = |at: usize| self.clips[at].sample(&bones);
        let clips = spread(self.clips.len(), THREADS, clip);
        let clips = clips.into_iter().collect::<Result<_, _>>()?;
        Ok((bones, clips))
    }

    /// Builds it as a set's piece, or `None` if it has no surface. One that `joins` others may be
    /// in parts that don't touch.
    pub(crate) fn piece(&self, fineness: Fineness, joins: bool) -> Result<Option<Built>, String> {
        let nothing = |part: &Part| part.over().is_nothing();
        if self.parts.iter().all(nothing) {
            return Ok(None);
        }
        let parts = self.parts.iter().filter(|part| !nothing(part)).cloned();
        let model = Self {
            parts: parts.collect(),
            ..self.clone()
        };
        let built = model.made(fineness, joins)?;
        let empty = built.meshes.iter().all(|mesh| mesh.indices.is_empty());
        Ok((!empty).then_some(built))
    }

    /// `joins` leaves out the checks of what's whole by itself.
    fn made(&self, fineness: Fineness, joins: bool) -> Result<Built, String> {
        let (mut least, mut most) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for part in &self.parts {
            let (low, high) = part.over().bounds();
            let size = high - low;
            if !size.is_finite() || size.min_element() <= 0.0 {
                return Err(format!("a part is empty: its box is {low} to {high}"));
            }
            if part.over().deep() > MOST_NESTED {
                return Err(format!(
                    "a part has {} shapes one in another, over {MOST_NESTED}",
                    part.over().deep()
                ));
            }
            (least, most) = (least.min(low), most.max(high));
        }
        let mut longest = (most - least).max_element();
        // How far it's seen to reach sets its step, not a box round more than shows.
        let given = match fineness {
            Fineness::Step(step) => longest / MOST_GIVEN > step,
            Fineness::Usual | Fineness::Across(_) => true,
        };
        if given && !joins && self.step.is_none() {
            let shapes: Vec<&Shape> = self.parts.iter().map(Part::over).collect();
            let (least, most) = extent::measured(&shapes);
            longest = (most - least).max_element();
        }
        let given = match fineness {
            Fineness::Usual => longest / STEPS,
            Fineness::Step(step) => step.max(longest / MOST_GIVEN),
            Fineness::Across(steps) => longest / steps.clamp(1.0, MOST_GIVEN),
        };
        let step = self.step.unwrap_or(given);
        if !step.is_finite() || step <= 0.0 {
            return Err(format!("a step is a length in metres over 0, not {step}"));
        }
        let bones = self.rig.bones()?;
        // What comes and goes covers nothing, and what isn't there at rest is no part of how it stands.
        let shown = rig::shown(&bones);
        let shows = |mesh: &Mesh, when: usize| {
            shown.is_empty()
                || mesh
                    .joints
                    .iter()
                    .any(|joints| shown[usize::from(joints[0])][when])
        };
        let mut check = check::Check::default();
        let mut meshes = Vec::new();
        // Each solid part that always shows, with its bones, and where its meshes end.
        let mut worn: Vec<(Option<Shape>, usize)> = Vec::new();
        let mut grown = Vec::new();
        // A set's pieces are spread already.
        let threads = if joins { 1 } else { THREADS };
        let solid = |index: usize| -> Result<Option<Meshed>, String> {
            let part = &self.parts[index];
            let over = part.over().rigged(&bones)?;
            Ok(match part {
                Part::Solid { step: own, .. } => {
                    let (low, high) = over.bounds();
                    let most = (high - low).max_element();
                    // A bake keeps the grid where its file asks for no facets, and a set's pieces meet
                    // on it.
                    let each = over.pieces().into_iter().map(|piece| {
                        let flat = !joins && (fineness == Fineness::Usual || piece.is_faceted());
                        let flat = flat.then(|| flat::mesh(&piece, !bones.is_empty()));
                        (piece, flat.flatten())
                    });
                    let each: Vec<_> = each.collect();
                    // No finer than a mesh goes, for a small thing on a large part.
                    let finest = most / MOST_STEPS * 1.001;
                    let fit = over.fit_step(step, !joins).max(finest);
                    let step = match own {
                        Some(own) => *own,
                        None if joins || each.iter().all(|(_, flat)| flat.is_some()) => fit,
                        None => mesh::affordable(&over, step, fit),
                    };
                    // Whole steps to a metre, so that pieces' vertices meet.
                    let step = match joins && step > 0.0 {
                        true => 1.0 / (1.0 / step).ceil(),
                        false => step,
                    };
                    if step.is_nan() || step <= 0.0 || most / step > MOST_STEPS {
                        return Err(format!(
                            "a step of {step} m is too fine for a part {most:.2} m long: the \
                             finest is {:.4} m",
                            most / MOST_STEPS
                        ));
                    }
                    let (mut made, mut lost) = (Vec::new(), Lost::default());
                    for (piece, flat) in each {
                        match flat {
                            Some(flat) => made.extend(flat),
                            None => {
                                // Pieces that join keep one grid, and a part its own step.
                                let (meshes, missing) = match joins || own.is_some() {
                                    true => mesh::mesh(&piece, step, &bones)?,
                                    false => mesh::whole_mesh(&piece, step, [fit, finest], &bones)?,
                                };
                                made.extend(meshes);
                                lost.add(missing);
                            }
                        }
                    }
                    Some(Meshed {
                        over,
                        step,
                        made,
                        lost,
                    })
                }
                Part::Leaves(_) | Part::Blades(_) => None,
            })
        };
        let solids = spread(self.parts.len(), threads, solid);
        for (index, (part, solid)) in self.parts.iter().zip(solids).enumerate() {
            match part {
                Part::Solid { .. } => {
                    let Meshed {
                        over,
                        step,
                        mut made,
                        lost,
                    } = solid?.expect("a solid part's");
                    // One with no surface is told, as a model may do without it.
                    let stays = made.is_empty() || made.iter().any(|mesh| shows(mesh, 0));
                    check.solid(&over, step, &made, &lost, stays, joins);
                    if joins {
                        // A piece is open at its sides, where what other parts cover would show. Where
                        // two lie on one plane, as grass and the ground it's cut from do, the later
                        // shows.
                        for (other, over) in self.parts.iter().enumerate() {
                            // How far under its own surface, and how deep in the other's that is. No
                            // less than on it, or a gap would show along the later's edge.
                            let (under, deep) = if other > index {
                                (0.5, 0.0)
                            } else {
                                (0.0, 0.6)
                            };
                            if let Part::Solid { shape, .. } = over
                                && other != index
                            {
                                let [under, deep, long] = [under, deep, 8.0].map(|of| of * step);
                                for mesh in &mut made {
                                    mesh.uncover(shape, |out| -out * under, deep, long);
                                }
                            }
                        }
                    }
                    meshes.extend(made);
                    worn.push((stays.then_some(over), meshes.len()));
                }
                Part::Leaves(leaves) => {
                    grown.extend(leaves.mesh(&part.over().rigged(&bones)?, &bones)?);
                }
                Part::Blades(blades) => {
                    grown.extend(blades.mesh(&part.over().rigged(&bones)?, &bones)?);
                }
            }
        }
        if meshes.is_empty() && grown.is_empty() && !joins {
            let why = check.findings.first().map(|found| found.message.as_str());
            let why = why.unwrap_or("its shapes cut it all away");
            return Err(format!("the model has no surface: {why}"));
        }
        let stands: Vec<&Mesh> = meshes.iter().filter(|mesh| shows(mesh, 1)).collect();
        check.whole(&stands, step, joins);
        if !joins && !bones.is_empty() {
            undress(&mut meshes, &worn, (step * 0.8).max(longest * 0.004));
        }
        let solids = meshes.len();
        meshes.extend(grown);
        meshes.iter_mut().for_each(Mesh::name);
        let (bones, clips) = self.poses()?;
        Ok(Built {
            meshes,
            solids,
            bones,
            clips,
            findings: check.findings,
            step,
        })
    }
}

/// How many times as deep what no bone moves alike must lie to be covered.
const SLIDES: f32 = 4.0;

/// Leaves out what other parts cover however the model bends, such as skin under a sleeve, which would
/// show through it as it does. Covered means `deep` metres or more inside a part that the same bones
/// move, and deeper the less alike they do, because it slides under its cover then. Each of `worn` is a
/// part, if it covers, and where its own of `meshes` end.
fn undress(meshes: &mut [Mesh], worn: &[(Option<Shape>, usize)], deep: f32) {
    let covered = |index: usize| -> Vec<bool> {
        let mesh = &meshes[index];
        let own = worn.partition_point(|(_, end)| *end <= index);
        let (low, high) = mesh
            .positions
            .iter()
            .fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(low, high), at| {
                (low.min(*at), high.max(*at))
            });
        let over: Vec<&Shape> = (worn.iter().enumerate())
            .filter_map(|(other, (shape, _))| shape.as_ref().filter(|_| other != own))
            .filter(|shape| {
                let (its_low, its_high) = shape.bounds();
                its_low.cmplt(high).all() && its_high.cmpgt(low).all()
            })
            .collect();
        let covers = |vertex: usize, shape: &Shape| {
            let at = mesh.positions[vertex];
            let (low, high) = shape.bounds();
            if !(at.cmpge(low).all() && at.cmple(high).all()) {
                return false;
            }
            let under = -shape.at(at);
            if under <= deep {
                return false;
            }
            let alike = shape.pulls(at, mesh.joints[vertex], mesh.weights[vertex]);
            alike > 0.5 && under > deep * (1.0 + SLIDES * (1.0 - alike))
        };
        let mut covered: Vec<bool> = (0..mesh.positions.len())
            .map(|vertex| over.iter().any(|shape| covers(vertex, shape)))
            .collect();
        if mesh.exact {
            // A face's middle may show where its corners don't.
            for corners in mesh.indices.as_chunks::<3>().0 {
                let of = corners.map(|at| at as usize);
                let shows = |at: Vec3| !over.iter().any(|shape| shape.at(at) < -deep);
                if of.iter().all(|&at| covered[at]) && mesh.spots(corners, deep * 4.0).any(shows) {
                    of.iter().for_each(|&at| covered[at] = false);
                }
            }
        }
        covered
    };
    let covered = spread(meshes.len(), THREADS, covered);
    for (mesh, covered) in meshes.iter_mut().zip(covered) {
        mesh.leave_out(&covered);
    }
}

/// A solid part as it's meshed: with its bones, its spacing and its meshes.
struct Meshed {
    over: Shape,
    step: f32,
    made: Vec<Mesh>,
    lost: Lost,
}

/// The most threads a model or a set is built on, so that other work keeps most of a machine.
const THREADS: usize = 4;

/// What `work` gives for each of `count` places, in order, on up to `threads` threads.
fn spread<T: Send>(count: usize, threads: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let known = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = known.min(threads).min(count).max(1);
    if threads == 1 {
        return (0..count).map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, T)> = std::thread::scope(|scope| {
        let work = || {
            let mut done = Vec::new();
            loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                if at >= count {
                    return done;
                }
                done.push((at, work(at)));
            }
        };
        let others: Vec<_> = (1..threads).map(|_| scope.spawn(work)).collect();
        let own = work();
        let joined = others.into_iter().map(|other| match other.join() {
            Ok(done) => done,
            Err(panicked) => std::panic::resume_unwind(panicked),
        });
        own.into_iter()
            .chain(joined.flatten().collect::<Vec<_>>())
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, made)| made).collect()
}

impl Part {
    /// The shape it's made of or grows on.
    fn over(&self) -> &Shape {
        match self {
            Self::Solid { shape, .. } => shape,
            Self::Leaves(leaves) => &leaves.over,
            Self::Blades(blades) => &blades.over,
        }
    }
}

/// Hashes whole places fast. Nothing goes over a map in its order, so no result depends on it.
#[derive(Default)]
struct Mix(u64);

impl std::hash::Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 32
    }

    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&byte| self.write_u64(byte.into()));
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(23) ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }

    fn write_i32(&mut self, value: i32) {
        self.write_u64(value as u64);
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

/// A map by whole places.
type Places<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<Mix>>;

#[cfg(test)]
mod tests;
