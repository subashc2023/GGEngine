//! What an artist who can't see a model should know of it.

use std::collections::{BTreeMap, BTreeSet};

use gg_core::math::{IVec3, Vec3};

use crate::Places;
use crate::mesh::{Broken, Lost, Mesh};
use crate::shape::Shape;

/// Something to look at in a model. It's advice, as only an eye can judge.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    /// `thin`, `open`, `hidden`, `floats`, `below` or `seam`.
    pub kind: &'static str,
    /// The line of the file that made what it's about.
    pub line: u32,
    pub message: String,
}

/// The bit of a line whose shape was given to the file, as a body's is. What it wears may cover it.
pub const GIVEN: u32 = 1 << 31;

/// The most findings of a kind, as the first few say enough.
const MOST: usize = 6;

/// How far in metres a model may sink before it's told.
const BELOW: f32 = 0.03;

#[derive(Default)]
pub(crate) struct Check {
    pub(crate) findings: Vec<Finding>,
    /// The shape of each solid part that always shows.
    parts: Vec<Shape>,
    /// The widest spacing any was meshed at, which tells what touches.
    widest: f32,
}

impl Check {
    /// Checks a part, `shape` meshed at `step` as `made`, which misses what's `lost`. It covers others if
    /// it `stays`, and is open at its sides if it `joins` others.
    pub(crate) fn solid(
        &mut self,
        shape: &Shape,
        step: f32,
        made: &[Mesh],
        lost: &Lost,
        stays: bool,
        joins: bool,
    ) {
        self.parts.extend(stays.then(|| shape.clone()));
        self.widest = self.widest.max(step);
        let shown: BTreeSet<u32> = made
            .iter()
            .flat_map(|mesh| mesh.lines.iter().copied())
            .collect();
        // What others are only met with says where they end, and may well not show.
        let mut told = BTreeSet::new();
        shape.masks(&mut |line| {
            told.insert(line);
        });
        let mut found = |kind, line, message| {
            self.findings.push(Finding {
                kind,
                line,
                message,
            });
        };
        let mend = "thicken it or lower the step";
        shape.solids(&mut |stood| {
            let line = stood.line;
            if line & GIVEN != 0 || shown.contains(&line) || !told.insert(line) {
                return;
            }
            let (called, thin) = (stood.solid.called(), stood.thinnest());
            if thin < step {
                let message = format!(
                    "this {called} is {thin:.3} m thin, under the mesh's step of {step:.3} m, so \
                     it's lost: {mend}"
                );
                found("thin", line, message);
            } else if lost.lines.contains_key(&line) {
                let message = format!(
                    "what's left of this {called} is thinner than the mesh's step of {step:.3} m, so \
                     it's lost: {mend}"
                );
                found("thin", line, message);
            } else if stood.cuts {
                let message = format!("this {called} cuts nothing: it misses what it's cut from");
                found("hidden", line, message);
            } else {
                let message =
                    format!("this {called} doesn't show: other shapes cover it, or cuts remove it");
                found("hidden", line, message);
            }
        });
        let step = lost.step;
        for Broken { line, share, told } in lost.broken(shape, made) {
            if told && shown.contains(&line) {
                let message = format!(
                    "this is thinner than the mesh's step of {step:.3} m, so about {:.0}% of it is \
                     missing: {mend}",
                    share * 100.0
                );
                found("thin", line, message);
            }
        }
        for (&line, count) in lost.open.iter().filter(|_| !joins).take(MOST) {
            let message = format!(
                "its mesh is open in {count} places, where its box cuts it off: it's a fault of the \
                 modeler's, not the file's"
            );
            found("open", line, message);
        }
        self.findings.truncate(MOST * 3);
    }

    /// Checks all of `meshes` together: what one part hides of another, and what floats, unless it
    /// `joins` others.
    pub(crate) fn whole(&mut self, meshes: &[&Mesh], step: f32, joins: bool) {
        // What one part hides another may show, as a shape that parts are cut by and one is made of.
        let shown: BTreeSet<u32> = (meshes.iter())
            .flat_map(|mesh| mesh.lines.iter().copied())
            .collect();
        (self.findings).retain(|told| !(told.kind == "hidden" && shown.contains(&told.line)));
        // Each line's places, of which a few hundred tell.
        let mut lines: BTreeMap<u32, Vec<Vec3>> = BTreeMap::new();
        if self.parts.len() > 1 {
            for mesh in meshes {
                for (at, line) in mesh.places(self.widest * 2.0) {
                    lines.entry(line).or_default().push(at);
                }
            }
        }
        let covered = lines.iter().filter(|(line, places)| {
            if *line & GIVEN != 0 {
                return false;
            }
            let each = (places.len() / 400).max(1);
            let inside = |at: &Vec3| {
                (self.parts.iter()).any(|shape| {
                    let (low, high) = shape.bounds();
                    at.cmpge(low).all() && at.cmple(high).all() && shape.at(*at) < -step * 0.5
                })
            };
            places.iter().step_by(each).all(inside)
        });
        let covered: Vec<u32> = covered.map(|(&line, _)| line).collect();
        for line in covered.into_iter().take(MOST) {
            self.findings.push(Finding {
                kind: "hidden",
                line,
                message: "this doesn't show: it lies inside another part".to_owned(),
            });
        }
        if joins {
            return;
        }
        self.floats(meshes);
        let places = meshes
            .iter()
            .flat_map(|mesh| mesh.positions.iter().zip(&mesh.lines));
        let lowest = places.min_by(|a, b| a.0.z.total_cmp(&b.0.z));
        if let Some((at, &line)) = lowest
            && at.z < -BELOW
        {
            self.findings.push(Finding {
                kind: "below",
                line,
                message: format!(
                    "this reaches {:.2} m below the ground, which is z = 0: raise it, or cut it \
                     level",
                    -at.z
                ),
            });
        }
    }

    /// Finds pieces that touch nothing else.
    fn floats(&mut self, meshes: &[&Mesh]) {
        // Cells of two steps: those next to each other touch.
        let side = self.widest * 2.0;
        let mut cells: Places<IVec3, u32> = Places::default();
        let mut held: Vec<(IVec3, Vec3, u32, u32)> = Vec::new();
        for mesh in meshes {
            for (at, line) in mesh.places(side) {
                let cell = (at / side).floor().as_ivec3();
                let index = *cells.entry(cell).or_insert_with(|| {
                    held.push((cell, Vec3::ZERO, 0, line));
                    held.len() as u32 - 1
                });
                let of = &mut held[index as usize];
                of.1 += at;
                of.2 += 1;
            }
        }
        let mut piece: Vec<u32> = vec![u32::MAX; held.len()];
        let mut pieces: Vec<(u32, Vec3, u32)> = Vec::new();
        let mut stack = Vec::new();
        for start in 0..held.len() {
            if piece[start] != u32::MAX {
                continue;
            }
            let own = pieces.len() as u32;
            pieces.push((0, Vec3::ZERO, held[start].3));
            piece[start] = own;
            stack.push(start);
            while let Some(at) = stack.pop() {
                let (cell, sum, count, _) = held[at];
                let of = &mut pieces[own as usize];
                of.0 += count;
                of.1 += sum;
                for to in 0..27 {
                    let to = cell + IVec3::new(to % 3 - 1, to / 3 % 3 - 1, to / 9 - 1);
                    if let Some(&next) = cells.get(&to)
                        && piece[next as usize] == u32::MAX
                    {
                        piece[next as usize] = own;
                        stack.push(next as usize);
                    }
                }
            }
        }
        // The largest is what the others float from.
        let most = pieces.iter().map(|piece| piece.0).max().unwrap_or(0);
        let main = pieces.iter().position(|piece| piece.0 == most).unwrap_or(0);
        let places = |own: usize| -> Vec<Vec3> {
            let each = held.iter().zip(&piece);
            each.filter(|&(_, &of)| of as usize == own)
                .map(|((_, sum, count, _), _)| *sum / *count as f32)
                .collect()
        };
        let rest = places(main);
        let floating = pieces.iter().enumerate().filter(|&(own, _)| own != main);
        for (own, &(count, sum, line)) in floating.take(MOST) {
            let own = places(own);
            // What stands on the ground, as a tuft's blades do, floats from nothing.
            if own.iter().any(|at| at.z.abs() < side) {
                continue;
            }
            // A few hundred places tell how far.
            let each = (own.len() / 200).max(1);
            let gap = (own.iter().step_by(each))
                .flat_map(|a| rest.iter().map(|b| (*a - *b).length_squared()))
                .fold(f32::INFINITY, f32::min);
            let [x, y, z] = (sum / count as f32).to_array();
            self.findings.push(Finding {
                kind: "floats",
                line,
                message: format!(
                    "a piece round ({x:.2}, {y:.2}, {z:.2}) floats about {:.2} m from the rest: \
                     join it, unless it's meant to",
                    gap.sqrt()
                ),
            });
        }
    }
}
