//! Leaves and blades: many small pieces over a shape, thinner than its mesh's step.

use gg_core::math::Vec3;

use crate::finish::{Finish, Spot, Surface};
use crate::lot::{Dice, Lot};
use crate::mesh::{Mesh, mesh};
use crate::rig::Bone;
use crate::shape::Shape;

/// Leaves over a crown, a bush or a vine: pointed ovals that lie along its surface and droop.
///
/// Each is the color of the surface under it. Put them over a darker solid of the same shape, which
/// shows between them.
#[derive(Clone, Debug)]
pub struct Leaves {
    pub over: Shape,
    pub count: u32,
    /// About how long each is, in metres.
    pub size: f32,
    /// How far they hang from the surface, 0 to 1.
    pub droop: f32,
    /// How much lighter or darker each may be, as a share of its color.
    pub vary: f32,
    pub seed: u32,
    /// The ground they grow on, for a set's piece: `count` are then in each metre of it.
    pub lot: Option<Lot>,
}

/// Blades that stand on what faces up of a shape: grass, reeds, fur.
#[derive(Clone, Debug)]
pub struct Blades {
    pub over: Shape,
    pub count: u32,
    /// The tallest, and the widest at the foot, in metres.
    pub height: f32,
    pub width: f32,
    /// How far a tip bends sideways, as a share of its height.
    pub lean: f32,
    /// The color at the tips. The feet are the surface's.
    pub tip: Option<Vec3>,
    pub seed: u32,
    /// The ground they grow on, for a set's piece: `count` are then in each metre of it.
    pub lot: Option<Lot>,
}

/// The most of them a part has.
pub(crate) const MOST: u32 = 100_000;

/// Where one of them grows, and the way out of the surface there.
pub(crate) type Foot = (Vec3, Vec3);

/// A leaf's outline, along it and to its side.
const OUTLINE: [(f32, f32); 6] = [
    (0.0, 0.0),
    (0.3, 0.32),
    (0.65, 0.28),
    (1.0, 0.0),
    (0.65, -0.28),
    (0.3, -0.32),
];

/// The feet of `count` of them over `shape`, as even as chance makes them, where the surface faces up
/// by at least `up`, each with the numbers that shape what grows there.
///
/// On a `lot`, a foot and its numbers are the same in every metre that has it, so what stands over a
/// piece's side is whole in both.
fn feet(
    shape: &Shape,
    count: u32,
    up: Option<f32>,
    seed: u32,
    lot: Option<&Lot>,
) -> Result<Vec<(Foot, Dice)>, String> {
    if count > MOST {
        return Err(format!(
            "a part grows at most {MOST} leaves or blades, not {count}"
        ));
    }
    if let Some(lot) = lot {
        let each = (0..count).flat_map(|index| {
            let mut dice = Dice::of(seed, index);
            let found = lot.grown(shape, &mut dice, up);
            found.into_iter().map(move |foot| (foot, Dice(dice.0)))
        });
        return Ok(each.collect());
    }
    let mut dice = Dice(seed);
    let found = places(shape, count, up.unwrap_or(-1.0), &mut dice)?;
    let each = found.into_iter().enumerate();
    Ok(each
        .map(|(index, foot)| (foot, Dice::of(dice.0, index as u32)))
        .collect())
}

/// `count` places over `shape`, each with the way out there.
fn places(shape: &Shape, count: u32, up: f32, dice: &mut Dice) -> Result<Vec<Foot>, String> {
    let (low, high) = shape.bounds();
    let step = (high - low).max_element() / 48.0;
    let (made, _) = mesh(shape, step, &[])?;
    let mut whole = 0.0;
    let mut sides = Vec::new();
    for mesh in &made {
        for corners in mesh.indices.as_chunks::<3>().0 {
            let at = [0, 1, 2].map(|i| mesh.positions[corners[i] as usize]);
            let out = [0, 1, 2].map(|i| mesh.normals[corners[i] as usize]);
            let front = (at[1] - at[0]).cross(at[2] - at[0]);
            if front.normalize_or_zero().z < up {
                continue;
            }
            whole += front.length();
            sides.push((whole, at, out));
        }
    }
    if sides.is_empty() {
        return Err("nothing of a shape that grows blades faces up".to_owned());
    }
    let found = (0..count).map(|_| {
        let share = dice.roll(0.0, whole);
        let side = sides
            .partition_point(|(to, ..)| *to < share)
            .min(sides.len() - 1);
        let (_, at, out) = sides[side];
        let (mut u, mut v) = (dice.roll(0.0, 1.0), dice.roll(0.0, 1.0));
        if u + v > 1.0 {
            (u, v) = (1.0 - u, 1.0 - v);
        }
        let mix = |of: [Vec3; 3]| of[0] + (of[1] - of[0]) * u + (of[2] - of[0]) * v;
        (mix(at), mix(out).normalize_or(Vec3::Z))
    });
    Ok(found.collect())
}

/// The one of `meshes` for `surface`, as each takes light one way.
fn of_surface(meshes: &mut Vec<Mesh>, surface: Surface) -> &mut Mesh {
    let known = meshes.iter().position(|mesh| mesh.surface == surface);
    let at = known.unwrap_or_else(|| {
        meshes.push(Mesh {
            surface,
            ..Mesh::default()
        });
        meshes.len() - 1
    });
    &mut meshes[at]
}

impl Leaves {
    /// `over` is its shape, its bones found. A mesh for each surface that they grow on.
    pub(crate) fn mesh(&self, over: &Shape, bones: &[Bone]) -> Result<Vec<Mesh>, String> {
        let mut meshes = Vec::new();
        let feet = feet(over, self.count, None, self.seed, self.lot.as_ref())?;
        for ((at, out), mut dice) in feet {
            let finish = over.finish(at, &Spot::new(at, out));
            let mesh = of_surface(&mut meshes, finish.surface);
            self.grow(mesh, (at, out), finish, &mut dice, !bones.is_empty());
        }
        Ok(meshes)
    }

    /// Adds the leaf at a foot, whose surface has `finish`, to `mesh`.
    pub(crate) fn grow(
        &self,
        mesh: &mut Mesh,
        (at, out): Foot,
        mut finish: Finish,
        dice: &mut Dice,
        rigged: bool,
    ) {
        finish.color *= 1.0 + self.vary * dice.roll(-1.0, 1.0);
        let down = Vec3::new(dice.roll(-0.6, 0.6), dice.roll(-0.6, 0.6), -1.0);
        let along = (down - out * down.dot(out)).normalize_or(Vec3::X);
        let along = along + out * dice.roll(0.1, 0.5) - Vec3::Z * self.droop;
        let along = along.normalize_or(Vec3::NEG_Z);
        let across = out.cross(along).normalize_or(Vec3::X);
        let long = self.size * dice.roll(0.65, 1.15);
        // Off the solid, as its surface bends less than its mesh may.
        let foot = at + out * (self.size * 0.12);
        let first = mesh.positions.len() as u32;
        for (forth, side) in OUTLINE {
            let place = foot + (along * forth + across * side) * long;
            let normal = (out + across * (side * 0.6)).normalize_or(out);
            mesh.push(place, normal, &finish, rigged);
        }
        // Counterclockwise seen from outside, as `along`, `across` and `out` are a right hand's.
        for corners in [[0, 5, 1], [1, 5, 4], [1, 4, 2], [2, 4, 3]] {
            mesh.indices.extend(corners.map(|corner| first + corner));
        }
    }
}

impl Blades {
    /// `over` is its shape, its bones found. A mesh for each surface that they grow on.
    pub(crate) fn mesh(&self, over: &Shape, bones: &[Bone]) -> Result<Vec<Mesh>, String> {
        let mut meshes = Vec::new();
        let feet = feet(over, self.count, Some(0.55), self.seed, self.lot.as_ref())?;
        for ((at, out), mut dice) in feet {
            let root = over.finish(at, &Spot::new(at, out));
            let mesh = of_surface(&mut meshes, root.surface);
            self.grow(mesh, (at, out), &root, &mut dice, !bones.is_empty());
        }
        Ok(meshes)
    }

    /// Adds the blade at a foot, whose surface has `root`, to `mesh`.
    pub(crate) fn grow(
        &self,
        mesh: &mut Mesh,
        (at, out): Foot,
        root: &Finish,
        dice: &mut Dice,
        rigged: bool,
    ) {
        const LEVELS: u32 = 4;
        let tall = self.height * dice.roll(0.55, 1.0);
        let wide = self.width * dice.roll(0.7, 1.0) / 2.0;
        let way = Vec3::new(dice.roll(-1.0, 1.0), dice.roll(-1.0, 1.0), 0.0);
        let bend = way.normalize_or(Vec3::X) * (tall * self.lean * dice.roll(0.2, 1.0));
        // Three sides, so it shows from all round.
        let turn = Vec3::new(dice.roll(-1.0, 1.0), dice.roll(-1.0, 1.0), 0.0);
        let a = turn.normalize_or(Vec3::X);
        let b = Vec3::new(-a.y, a.x, 0.0);
        let sides = [a, b * 0.866 - a * 0.5, -b * 0.866 - a * 0.5];
        let first = mesh.positions.len() as u32;
        for level in 0..=LEVELS {
            let t = level as f32 / LEVELS as f32;
            let middle = at + bend * (t * t) + Vec3::Z * (tall * t - self.width * 0.3);
            let half = wide * (1.0 - t * t) + wide * 0.04;
            let mut finish = *root;
            if let Some(tip) = self.tip {
                finish.color += (tip - finish.color) * t;
            }
            for side in sides {
                // Lit from above mostly, so a tuft reads as one soft mass.
                let normal = (side * 0.5 + out).normalize_or(out);
                mesh.push(middle + side * half, normal, &finish, rigged);
            }
        }
        for level in 0..LEVELS {
            for side in 0..3 {
                let next = (side + 1) % 3;
                let [a, b] = [first + level * 3 + side, first + level * 3 + next];
                mesh.indices.extend([a, b, b + 3, a, b + 3, a + 3]);
            }
        }
    }
}
