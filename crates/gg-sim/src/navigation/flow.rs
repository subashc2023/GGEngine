//! Flow fields: one field per destination, which every agent heading there follows.
//!
//! A field holds each navmesh cell's distance to the destination along the navmesh. Fast marching
//! finds it (Sethian, "A fast marching level set method for monotonically advancing fronts",
//! 1996). The distance solves |∇T| = 1 over the cells, so ways run straight across open floor,
//! not along a grid's eight directions. An agent heads down the field, its way blended between the
//! four cells round it.
//!
//! A field is made once per destination and navmesh, and kept while agents follow it. So a crowd
//! of any size costs one march. A field depends only on the navmesh and the destination, so a
//! copy of the world makes the same one: fields aren't simulation state.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use gg_core::math::{Vec2, Vec3};

use super::mesh::NavMesh;

/// Within how many cells' distance of its goal an agent heads straight for the goal.
///
/// The field's way is coarse within a cell or two, and the goal is in sight there.
const STRAIGHT: f32 = 2.0;

/// How many cells round the goal take their straight distance to it, where it's in sight.
///
/// Marching from a point is least accurate near it, and its error carries on. Starting from a
/// disc of exact distances brings a diagonal's error from some 6% to 2%.
const SEEDED: u32 = 3;

/// A field toward one destination.
pub(super) struct Field {
    /// The [`NavAgent::planned`](super::NavAgent::planned) of agents following it: the navmesh's
    /// fingerprint mixed with the destination.
    pub(super) key: u64,
    /// The destination snapped to the navmesh, in its space; `None` off the navmesh.
    pub(super) goal: Option<Vec3>,
    /// Each cell's distance to `goal` along the navmesh, in units, by its index in the navmesh's
    /// cells. Infinite where no way reaches. Empty without a goal.
    pub(super) distance: Vec<f32>,
    /// Whether an agent followed it this tick.
    used: bool,
    /// How many agents followed it this tick.
    pub(super) followers: u32,
}

/// Where a field sends an agent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Way {
    /// Down the field: a unit vector across.
    Down(Vec2),
    /// Straight for the goal, which is within [`STRAIGHT`] cells along the field.
    Straight,
    /// Back onto the navmesh, at this point, from off it.
    Onto(Vec3),
    /// Nowhere: no way reaches the goal, or the agent is far off the navmesh.
    None,
}

/// The fields agents follow, and what marches work in.
///
/// A tick keeps the fields agents followed and lets the rest go, keeping their memory. So ticks
/// allocate nothing once fields have room.
#[derive(Default)]
pub(super) struct Fields {
    pub(super) fields: Vec<Field>,
    spare: Vec<Vec<f32>>,
    open: BinaryHeap<Open>,
    done: Vec<bool>,
}

/// A cell the march has reached, by its distance so far, the least first, then its index.
#[derive(Clone, Copy)]
struct Open {
    distance: f32,
    cell: u32,
    x: u32,
    z: u32,
}

impl PartialEq for Open {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Open {}

impl PartialOrd for Open {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Open {
    /// Reversed, so the heap gives the least distance first, and of equals the least cell.
    fn cmp(&self, other: &Self) -> Ordering {
        (other.distance.total_cmp(&self.distance)).then(other.cell.cmp(&self.cell))
    }
}

impl Fields {
    /// Starts a tick: no field is followed yet.
    pub(super) fn begin(&mut self) {
        for field in &mut self.fields {
            field.used = false;
            field.followers = 0;
        }
    }

    /// Ends a tick: lets go of the fields no agent followed, keeping their memory.
    pub(super) fn end(&mut self) {
        let spare = &mut self.spare;
        self.fields.retain_mut(|field| {
            if !field.used {
                spare.push(std::mem::take(&mut field.distance));
            }
            field.used
        });
    }

    /// The field toward `destination` on `mesh` under `key`, made if no field has the key.
    ///
    /// `key` must tell `mesh` and `destination` from every other pair, as
    /// [`plan_key`](super::agents::plan_key) does.
    pub(super) fn follow(&mut self, mesh: &NavMesh, key: u64, destination: Vec3) -> &Field {
        let at = match self.fields.iter().position(|field| field.key == key) {
            Some(at) => at,
            None => {
                let mut distance = self.spare.pop().unwrap_or_else(|| {
                    // A field's memory is new: the spares get room for it, so letting it go
                    // allocates nothing.
                    let made = self.fields.len() + self.spare.len() + 1;
                    self.spare.reserve(made);
                    Vec::new()
                });
                distance.clear();
                let goal = mesh.nearest(destination, mesh.height).map(|(_, at)| at);
                if let Some(goal) = goal.filter(|&goal| mesh.cell_at(goal).is_some()) {
                    distance.resize(mesh.cells.len(), f32::INFINITY);
                    self.march(mesh, goal, &mut distance);
                }
                self.fields.push(Field {
                    key,
                    goal: goal.filter(|_| !distance.is_empty()),
                    distance,
                    used: false,
                    followers: 0,
                });
                self.fields.len() - 1
            }
        };
        let field = &mut self.fields[at];
        field.used = true;
        field.followers += 1;
        field
    }

    /// How many agents followed the field of key `key` this tick.
    pub(super) fn followers(&self, key: u64) -> u32 {
        let field = self.fields.iter().find(|field| field.key == key);
        field.map_or(0, |field| field.followers)
    }

    /// Fills `distance` with each cell's distance along `mesh` to `goal`, a point on it, by fast
    /// marching.
    ///
    /// - The cells within [`SEEDED`] of the goal's, on its floor, from whose middle it's in sight,
    ///   start at their straight distance to it.
    /// - Cells join across their four sides where an agent steps from one floor to the other.
    /// - Cells are taken least distance first, and of equals the least index, so the bits are the
    ///   same on every platform.
    /// - A cell's distance comes from its taken neighbors along X and along Z: one cell on from
    ///   the nearer, or where fronts from both meet.
    fn march(&mut self, mesh: &NavMesh, goal: Vec3, distance: &mut [f32]) {
        let _zone = gg_core::zone!();
        let done = &mut self.done;
        done.clear();
        done.resize(distance.len(), false);
        let open = &mut self.open;
        open.clear();
        let Some((cell, [x, z])) = mesh.cell_at(goal) else {
            return;
        };
        let size = mesh.cell_size;
        let floor = mesh.cells[cell as usize].floor;
        let across = Vec2::new(goal.x, goal.z);
        for z in z.saturating_sub(SEEDED)..=z + SEEDED {
            for x in x.saturating_sub(SEEDED)..=x + SEEDED {
                let Some(cell) = mesh.cell_onto(x, z, floor) else {
                    continue;
                };
                let middle = Vec3::new(
                    mesh.min.x + (x as f32 + 0.5) * size,
                    mesh.height_of(mesh.cells[cell as usize].floor),
                    mesh.min.z + (z as f32 + 0.5) * size,
                );
                // Sight is checked from the middle, which stands on its own floor.
                let seen = mesh.in_sight(Vec2::new(middle.x, middle.z), middle.y, goal);
                if !seen {
                    continue;
                }
                let straight = Vec2::new(middle.x, middle.z).distance(across);
                distance[cell as usize] = straight;
                open.push(Open {
                    distance: straight,
                    cell,
                    x,
                    z,
                });
            }
        }
        if open.is_empty() {
            // Not even its own cell sees it, as at a cell's far corner: the march starts there.
            distance[cell as usize] = 0.0;
            open.push(Open {
                distance: 0.0,
                cell,
                x,
                z,
            });
        }
        while let Some(Open { cell, x, z, .. }) = open.pop() {
            if done[cell as usize] {
                continue;
            }
            done[cell as usize] = true;
            let floor = mesh.cells[cell as usize].floor;
            let sides = [
                (x.wrapping_sub(1), z),
                (x.wrapping_add(1), z),
                (x, z.wrapping_sub(1)),
                (x, z.wrapping_add(1)),
            ];
            for (x, z) in sides {
                let Some(next) = mesh.cell_onto(x, z, floor) else {
                    continue;
                };
                if done[next as usize] {
                    continue;
                }
                let floor = mesh.cells[next as usize].floor;
                let taken = |x: u32, z: u32| {
                    mesh.cell_onto(x, z, floor)
                        .filter(|&cell| done[cell as usize])
                        .map_or(f32::INFINITY, |cell| distance[cell as usize])
                };
                let along_x = least(taken(x.wrapping_sub(1), z), taken(x.wrapping_add(1), z));
                let along_z = least(taken(x, z.wrapping_sub(1)), taken(x, z.wrapping_add(1)));
                let reached = solve(along_x, along_z, size);
                if reached < distance[next as usize] {
                    distance[next as usize] = reached;
                    open.push(Open {
                        distance: reached,
                        cell: next,
                        x,
                        z,
                    });
                }
            }
        }
    }
}

/// The lesser of `a` and `b`, compared, because `f32::min`'s zeros' signs are the platform's.
fn least(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

/// The distance at a cell `size` across whose nearest neighbors along X and Z are at `a` and `b`:
/// the solution of fast marching's quadratic, `(t - a)² + (t - b)² = size²`.
///
/// One neighbor far behind the other (or unreached) gives the nearer's distance plus a cell.
fn solve(a: f32, b: f32, size: f32) -> f32 {
    let (low, high) = if a < b { (a, b) } else { (b, a) };
    let apart = high - low;
    // Compared this way, an unreached neighbor's infinity takes this branch.
    if apart.partial_cmp(&size) != Some(Ordering::Less) {
        return low + size;
    }
    (low + high + (2.0 * size * size - apart * apart).sqrt()) * 0.5
}

impl Field {
    /// The distance along the field from `at` on `mesh` to the goal; infinite off the navmesh or
    /// where no way reaches.
    pub(super) fn along(&self, mesh: &NavMesh, at: Vec3) -> f32 {
        let cell = mesh
            .cell_at(at)
            .and_then(|(cell, _)| self.distance.get(cell as usize));
        cell.copied().unwrap_or(f32::INFINITY)
    }

    /// Where the field sends an agent at `at` on `mesh`, in the mesh's space.
    ///
    /// - Standing within [`STRAIGHT`] cells of the goal along the field: straight for it.
    /// - Standing on a cell the field reaches: down the field, blended between the four cells
    ///   round `at` on its floor by how near each one's middle is.
    /// - Off the navmesh within the agent's height: back to its nearest point.
    pub(super) fn way(&self, mesh: &NavMesh, at: Vec3) -> Way {
        let Some((cell, [x, z])) = mesh.cell_at(at) else {
            return match mesh.nearest(at, mesh.height) {
                Some((_, onto)) => Way::Onto(onto),
                None => Way::None,
            };
        };
        let Some(&here) = self.distance.get(cell as usize) else {
            return Way::None;
        };
        // Compared this way, an unreached cell's infinity goes nowhere.
        if here.partial_cmp(&f32::INFINITY) != Some(Ordering::Less) {
            return Way::None;
        }
        if here <= STRAIGHT * mesh.cell_size {
            return Way::Straight;
        }
        let floor = mesh.cells[cell as usize].floor;
        let size = mesh.cell_size;
        // Where `at` is among the cells' middles, in cells.
        let u = (at.x - mesh.min.x) / size - 0.5;
        let v = (at.z - mesh.min.z) / size - 0.5;
        let (x0, z0) = (u.floor(), v.floor());
        let (fx, fz) = (u - x0, v - z0);
        let mut sum = Vec2::ZERO;
        let corners = [
            (0, 0, (1.0 - fx) * (1.0 - fz)),
            (1, 0, fx * (1.0 - fz)),
            (0, 1, (1.0 - fx) * fz),
            (1, 1, fx * fz),
        ];
        for (dx, dz, weight) in corners {
            // A corner left of or below the heightfield is far out of range, so has no cell.
            let x = (x0 as i64 + dx) as u32;
            let z = (z0 as i64 + dz) as u32;
            let down = mesh
                .cell_onto(x, z, floor)
                .and_then(|cell| self.down(mesh, cell, x, z));
            if let Some(down) = down {
                sum += down * weight;
            }
        }
        let mut length = sum.length();
        if length.partial_cmp(&1e-6) != Some(Ordering::Greater) {
            // The blend cancels, as between two ways round a pillar: the agent's own cell decides.
            sum = self.down(mesh, cell, x, z).unwrap_or(Vec2::ZERO);
            length = sum.length();
        }
        if length > 0.0 {
            Way::Down(sum / length)
        } else {
            Way::None
        }
    }

    /// The way down the field from cell `cell` of column (`x`, `z`), across: toward each axis's
    /// nearer neighbor, by how much nearer the goal it is. Gives none for an unreached cell, and
    /// zero for the goal's.
    fn down(&self, mesh: &NavMesh, cell: u32, x: u32, z: u32) -> Option<Vec2> {
        let here = *self.distance.get(cell as usize)?;
        if here.partial_cmp(&f32::INFINITY) != Some(Ordering::Less) {
            return None;
        }
        let floor = mesh.cells[cell as usize].floor;
        let at = |x: u32, z: u32| {
            mesh.cell_onto(x, z, floor)
                .map_or(f32::INFINITY, |cell| self.distance[cell as usize])
        };
        let axis = |less: f32, more: f32| {
            if less < more {
                if less < here { less - here } else { 0.0 }
            } else if more < here {
                here - more
            } else {
                0.0
            }
        };
        let across = axis(at(x.wrapping_sub(1), z), at(x.wrapping_add(1), z));
        let up = axis(at(x, z.wrapping_sub(1)), at(x, z.wrapping_add(1)));
        Some(Vec2::new(across, up))
    }
}
