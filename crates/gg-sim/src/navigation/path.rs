//! Paths over a navmesh.
//!
//! A* searches the navmesh's polygons, portal to portal. Then the funnel algorithm pulls the path
//! taut through the portals, to the corners where it turns.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use gg_core::math::{Vec2, Vec3};

use super::bake::across;
use super::mesh::NavMesh;

/// No polygon or portal, in a search's links.
const NONE: u32 = u32::MAX;

/// What a path search works in.
///
/// It's kept between searches, so a search allocates nothing once sized to its navmesh. It holds:
///
/// - per polygon: its best cost so far, where the search entered it, the polygon and portal it came
///   through, and the searches it was seen and closed in;
/// - the open polygons by estimated cost;
/// - the path's portals and gates.
#[derive(Default)]
pub(super) struct Search {
    cost: Vec<f32>,
    at: Vec<Vec3>,
    parent: Vec<u32>,
    via: Vec<u32>,
    seen: Vec<u32>,
    closed: Vec<u32>,
    /// The search under way. `seen` and `closed` are stamped with it, so a search starts without
    /// clearing them.
    stamp: u32,
    open: BinaryHeap<Open>,
    /// The path's portals, start to end, each with the polygon it leads out of.
    chain: Vec<(u32, u32)>,
    gates: Vec<Gate>,
    /// The steps of the last path's search: cells looked at for its ends, polygons closed,
    /// portals tried and gates passed. The same navmesh and ends take the same steps everywhere,
    /// so a script pays by them.
    pub(super) steps: u64,
    /// The most steps a search takes before it stops, finding no path, if any. A script's search
    /// stops where its budget would.
    pub(super) most: Option<u64>,
}

/// An open polygon: its estimated cost to the end through it.
#[derive(Clone, Copy, Debug)]
struct Open {
    estimate: f32,
    polygon: u32,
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
    /// Reversed, so the heap gives the least estimate first, then the least polygon, at any order
    /// they came in.
    fn cmp(&self, other: &Self) -> Ordering {
        let by_estimate = other.estimate.total_cmp(&self.estimate);
        by_estimate.then(other.polygon.cmp(&self.polygon))
    }
}

/// A gate the funnel passes through: its ends seen from behind, and the polygon past it.
#[derive(Clone, Copy, Debug)]
struct Gate {
    left: Vec2,
    right: Vec2,
    polygon: u32,
}

impl Search {
    /// Sizes the search to `mesh`, so searching allocates nothing.
    ///
    /// It runs at the first search and after a bake.
    pub(super) fn fit(&mut self, mesh: &NavMesh) {
        let count = mesh.polygons.len();
        if self.cost.len() != count {
            self.cost = vec![0.0; count];
            self.at = vec![Vec3::ZERO; count];
            self.parent = vec![NONE; count];
            self.via = vec![NONE; count];
            self.seen = vec![0; count];
            self.closed = vec![0; count];
            self.stamp = 0;
        }
        let pushes = mesh.portals.len() + 1;
        self.open.reserve(pushes.saturating_sub(self.open.len()));
        self.chain.reserve(count.saturating_sub(self.chain.len()));
        self.gates
            .reserve((count + 2).saturating_sub(self.gates.len()));
    }

    /// The search under way, which counts searches while the navmesh's polygons are as many.
    #[cfg(test)]
    pub(super) fn stamp(&self) -> u32 {
        self.stamp
    }

    /// Starts a search with a new stamp. The stamps are cleared when they wrap.
    fn start(&mut self, mesh: &NavMesh) {
        self.fit(mesh);
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.seen.fill(0);
            self.closed.fill(0);
            self.stamp = 1;
        }
        self.open.clear();
    }
}

/// The funnel algorithm's `triarea2`: twice the signed area of triangle `a`, `b`, `c`.
///
/// It's positive where `c` turns clockwise from `b` about `a`, with X across and Z down.
fn triarea2(a: Vec2, b: Vec2, c: Vec2) -> f32 {
    let (ab, ac) = (b - a, c - a);
    ac.x * ab.y - ab.x * ac.y
}

/// Whether `a` and `b` are the same point, within a thousandth.
fn same(a: Vec2, b: Vec2) -> bool {
    a.distance_squared(b) < 1e-6
}

impl NavMesh {
    /// The point of portal `portal` that makes the way from `from` through it to `to` shortest.
    ///
    /// The point is at the floor of the polygon the portal leads to. It's where the line from
    /// `from` to `to` crosses the portal's line, held to the portal's ends. If both are on one
    /// side, the line goes to `to` mirrored across the portal. A search's costs then follow the
    /// taut path. A portal's middle (Detour's choice) doesn't, across a long rectangle.
    fn entry(&self, portal: u32, from: Vec2, to: Vec2) -> Vec3 {
        let portal = self.portals[portal as usize];
        let (a, b) = (self.corner(portal.a), self.corner(portal.b));
        let along = b - a;
        let side = |point: Vec2| along.perp_dot(point - a);
        let (from_side, to_side) = (side(from), side(to));
        let length = along.length_squared();
        let to = if from_side * to_side > 0.0 && length > 0.0 {
            to - along.perp() * (2.0 * to_side / length)
        } else {
            to
        };
        let (from_side, to_side) = (side(from), side(to));
        let t = if from_side != to_side && length > 0.0 {
            let crossing = from + (to - from) * (from_side / (from_side - to_side));
            (crossing - a).dot(along) / length
        } else {
            0.5
        };
        let at = a + along * t.clamp(0.0, 1.0);
        Vec3::new(at.x, self.floor_in(portal.to, at), at.y)
    }

    /// Replaces `corners` with the first `most` of those of the shortest path over the mesh from
    /// `from` to `to`.
    ///
    /// The corners are points on the mesh, past `from`. The last is `to`, unless the path has more
    /// than `most`. Each end is on the mesh where it is, else snapped to its nearest point within
    /// the agent's height ([`nearest`](Self::nearest)). Returns whether a path joins the ends. If
    /// not, `corners` is empty.
    pub(super) fn find_path(
        &self,
        search: &mut Search,
        (from, to): (Vec3, Vec3),
        corners: &mut Vec<Vec3>,
        most: usize,
    ) -> bool {
        corners.clear();
        search.steps = 0;
        let (Some((start, from)), Some((goal, to))) = (
            self.nearest_counted(from, self.height, &mut search.steps),
            self.nearest_counted(to, self.height, &mut search.steps),
        ) else {
            return false;
        };
        if !self.search(search, start, from, goal, to) {
            return false;
        }
        search.steps = search.steps.saturating_add(search.chain.len() as u64);
        self.funnel(search, (start, from), (goal, to), corners, most);
        true
    }

    /// Like [`find_path`](Self::find_path), and also records up to `most_corridor` polygons of
    /// the path (from start toward goal) into `corridor`.
    pub(super) fn find_path_corridor(
        &self,
        search: &mut Search,
        (from, to): (Vec3, Vec3),
        corners: &mut Vec<Vec3>,
        most_corners: usize,
        corridor: &mut Vec<u32>,
        most_corridor: usize,
    ) -> bool {
        corners.clear();
        corridor.clear();
        search.steps = 0;
        let (Some((start, from)), Some((goal, to))) = (
            self.nearest_counted(from, self.height, &mut search.steps),
            self.nearest_counted(to, self.height, &mut search.steps),
        ) else {
            return false;
        };
        if !self.search(search, start, from, goal, to) {
            return false;
        }
        if most_corridor > 0 {
            corridor.push(start);
            for &(_, portal) in search.chain.iter().take(most_corridor - 1) {
                corridor.push(self.portals[portal as usize].to);
            }
        }
        search.steps = search.steps.saturating_add(search.chain.len() as u64);
        self.funnel(search, (start, from), (goal, to), corners, most_corners);
        true
    }

    /// Pulls taut the path through polygon `corridor`, from `from` to `to`, writing its first
    /// `most` corners after `from` into `corners`.
    ///
    /// Returns `false` if `corridor` is empty or any consecutive pair lacks a connecting portal.
    pub(super) fn funnel_corridor(
        &self,
        search: &mut Search,
        corridor: &[u32],
        from: Vec3,
        to: Vec3,
        corners: &mut Vec<Vec3>,
        most: usize,
    ) -> bool {
        corners.clear();
        let (Some(&start), Some(&goal)) = (corridor.first(), corridor.last()) else {
            return false;
        };
        if (start as usize) >= self.polygons.len() || (goal as usize) >= self.polygons.len() {
            return false;
        }
        search.chain.clear();
        for pair in corridor.windows(2) {
            let Some(portal) = self.portal_between(pair[0], pair[1]) else {
                return false;
            };
            search.chain.push((pair[0], portal));
        }
        self.funnel(search, (start, from), (goal, to), corners, most);
        true
    }

    /// A* from polygon `start`, at `from`, to polygon `goal`, at `to`, like Detour's `findPath`.
    ///
    /// A polygon is entered at its portal's [`entry`](Self::entry) point from where its parent was
    /// entered. The cost is the way there from that point. The estimate is the way on to `to`.
    /// Leaves the path's portals in the search's chain. Returns whether a path joins the polygons.
    fn search(&self, search: &mut Search, start: u32, from: Vec3, goal: u32, to: Vec3) -> bool {
        search.start(self);
        search.chain.clear();
        if self.islands[start as usize] != self.islands[goal as usize] {
            search.steps = search.steps.saturating_add(1);
            return false;
        }
        let stamp = search.stamp;
        let first = start as usize;
        search.seen[first] = stamp;
        search.cost[first] = 0.0;
        search.at[first] = from;
        search.parent[first] = NONE;
        search.via[first] = NONE;
        search.open.push(Open {
            estimate: from.distance(to),
            polygon: start,
        });
        let mut found = false;
        while let Some(Open { polygon, .. }) = search.open.pop() {
            let p = polygon as usize;
            if search.closed[p] == stamp {
                continue;
            }
            search.closed[p] = stamp;
            if polygon == goal {
                found = true;
                break;
            }
            let [first, end] = self.polygons[p].portals;
            // A polygon closed and each portal it tries are steps, past the most of which the
            // search stops.
            search.steps = (search.steps.saturating_add(1)).saturating_add(u64::from(end - first));
            if search.most.is_some_and(|most| search.steps > most) {
                break;
            }
            for portal in first..end {
                let next = self.portals[portal as usize].to;
                let q = next as usize;
                if search.closed[q] == stamp {
                    continue;
                }
                let entry = self.entry(portal, across(search.at[p]), across(to));
                let mut cost = search.cost[p] + search.at[p].distance(entry);
                let left = if next == goal {
                    cost += entry.distance(to);
                    0.0
                } else {
                    entry.distance(to)
                };
                if search.seen[q] != stamp || cost < search.cost[q] {
                    search.seen[q] = stamp;
                    search.cost[q] = cost;
                    search.at[q] = entry;
                    search.parent[q] = polygon;
                    search.via[q] = portal;
                    search.open.push(Open {
                        estimate: cost + left,
                        polygon: next,
                    });
                }
            }
        }
        if !found {
            return false;
        }
        let mut at = goal;
        while at != start {
            let (parent, via) = (search.parent[at as usize], search.via[at as usize]);
            search.chain.push((parent, via));
            at = parent;
        }
        search.chain.reverse();
        true
    }

    /// Pulls taut the path the search's chain of portals makes, and writes its first `most` corners
    /// after `from` into `corners`.
    ///
    /// The path runs from `from` in polygon `start` to `to` in polygon `goal`. This is Mikko
    /// Mononen's "Simple Stupid Funnel Algorithm" (2010). Each portal's ends are taken left and
    /// right as seen from the middle of the polygon it leads out of. Each corner is at the floor of
    /// the polygon past its portal. The last corner is `to`. A corner, once followed by another, is
    /// final, so the first `most` are the whole path's.
    fn funnel(
        &self,
        search: &mut Search,
        (start, from): (u32, Vec3),
        (goal, to): (u32, Vec3),
        corners: &mut Vec<Vec3>,
        most: usize,
    ) {
        let gates = &mut search.gates;
        gates.clear();
        let (from_across, to_across) = (across(from), across(to));
        gates.push(Gate {
            left: from_across,
            right: from_across,
            polygon: start,
        });
        for &(out_of, portal) in &search.chain {
            let portal = self.portals[portal as usize];
            let (a, b) = (self.corner(portal.a), self.corner(portal.b));
            let behind = self.middle(out_of);
            let (left, right) = if triarea2(behind, a, b) >= 0.0 {
                (a, b)
            } else {
                (b, a)
            };
            gates.push(Gate {
                left,
                right,
                polygon: portal.to,
            });
        }
        gates.push(Gate {
            left: to_across,
            right: to_across,
            polygon: goal,
        });
        // Pushes a corner. Returns false for a corner past the first `most`, which isn't pushed.
        let mut push = |corner: Vec2, polygon: u32| {
            if corners.is_empty() && same(corner, from_across) {
                return true;
            }
            let at = Vec3::new(corner.x, self.floor_in(polygon, corner), corner.y);
            if corners.last() == Some(&at) {
                return true;
            }
            let room = corners.len() < most;
            if room {
                corners.push(at);
            }
            room
        };
        let mut apex = from_across;
        let (mut left, mut right) = (from_across, from_across);
        let (mut left_at, mut right_at) = (0, 0);
        let mut i = 1;
        while i < gates.len() {
            let gate = gates[i];
            if triarea2(apex, right, gate.right) <= 0.0 {
                if same(apex, right) || triarea2(apex, left, gate.right) > 0.0 {
                    right = gate.right;
                    right_at = i;
                } else {
                    // The right side crossed the left, so the left is a corner. Restart from it.
                    if !push(left, gates[left_at].polygon) {
                        return;
                    }
                    apex = left;
                    right = left;
                    right_at = left_at;
                    i = left_at + 1;
                    continue;
                }
            }
            if triarea2(apex, left, gate.left) >= 0.0 {
                if same(apex, left) || triarea2(apex, right, gate.left) < 0.0 {
                    left = gate.left;
                    left_at = i;
                } else {
                    if !push(right, gates[right_at].polygon) {
                        return;
                    }
                    apex = right;
                    left = right;
                    left_at = right_at;
                    i = right_at + 1;
                    continue;
                }
            }
            i += 1;
        }
        if corners
            .last()
            .is_some_and(|&last| same(across(last), to_across))
        {
            corners.pop();
        }
        if corners.len() < most {
            corners.push(to);
        }
    }
}
