//! Bounding volume hierarchies that shaders walk, built on the CPU.
//!
//! gg-renderer's path tracer walks them on a GPU without ray queries: one over each traced mesh's
//! triangles ([`triangles`]), and one over a scene's instances of those meshes ([`scene`]).
//!
//! - A hierarchy is a binary tree of boxes. A node's two children are neighbors, so a node holds
//!   one link. A box's corners are 16-bit counts: a mesh's positions' own, or a scene's, which
//!   span its instances.
//! - A build splits where the surface area heuristic costs least, over 16 bins an axis (Wald, "On
//!   fast Construction of SAH-based Bounding Volume Hierarchies", 2007).
//! - No node is deeper than its hierarchy's depth ([`MESH_DEPTH`], [`SCENE_DEPTH`]). So a shader's
//!   stack of that many links holds any walk. A split that would leave a side more items than the
//!   depth left holds gives way to one at the median.
//! - A scene's hierarchy is over parts of its instances' meshes, where it opens an instance, and
//!   in the world turned to its largest instances' axes, where that makes boxes smaller
//!   ([`Scene`]).
//!
//! It uses only arithmetic that IEEE 754 rounds one way, and no threads. So a build gives the same
//! nodes on every platform.
//!
//! It's a crate of its own so that development builds compile it optimized, as the workspace's
//! `.cargo/config.toml` says why. A package's optimization level can't be set for one module.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use gg_core::math::{DMat3, DMat4, DVec3};

/// In a node's link: the node is a leaf.
pub const LEAF: u32 = 1 << 31;

/// The deepest node of a mesh's hierarchy, the root being at 0.
pub const MESH_DEPTH: u32 = 40;

/// The deepest node of a hierarchy of boxes, the root being at 0.
pub const SCENE_DEPTH: u32 = 24;

/// The most triangles a mesh's leaf holds. A leaf's link has 3 bits for one less.
const LEAF_TRIANGLES: usize = 4;

/// How many bins a split sorts a node's items into along each axis.
const BINS: usize = 16;

/// A box, by its least and most corners.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds {
    least: [f32; 3],
    most: [f32; 3],
}

impl Bounds {
    /// The box that holds nothing: joining it with a box gives that box.
    const EMPTY: Self = Self {
        least: [f32::INFINITY; 3],
        most: [f32::NEG_INFINITY; 3],
    };

    fn join(&mut self, other: &Self) {
        for axis in 0..3 {
            self.least[axis] = self.least[axis].min(other.least[axis]);
            self.most[axis] = self.most[axis].max(other.most[axis]);
        }
    }

    fn add(&mut self, point: [f32; 3]) {
        self.join(&Self {
            least: point,
            most: point,
        });
    }

    /// Half its surface's area, which costs compare by.
    fn half_area(&self) -> f32 {
        let [x, y, z] = [0, 1, 2].map(|axis| self.most[axis] - self.least[axis]);
        x * y + y * z + z * x
    }
}

/// A mesh's triangles as a shader's rays find them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mesh {
    /// Its nodes, the root first: `Node` in gg-renderer's `shaders/trace.slang`.
    ///
    /// The first three words are the node's box in the positions' counts, as 16-bit halves, low
    /// first: its least corner's X, Y and Z, then its most corner's. The fourth is its link.
    ///
    /// - A leaf's link is [`LEAF`], one less than its triangle count in bits 28 to 30, and where
    ///   its first triangle is in `triangles` in the low 28.
    /// - Any other's is its first child's index. Its second child is the next node.
    pub nodes: Vec<[u32; 4]>,
    /// The triangles, in the leaves' order: `MeshTriangle` in gg-renderer's `shaders/trace.slang`.
    ///
    /// The first five words are the triangle's corners in the positions' counts, as 16-bit halves,
    /// low first: the first corner's X, Y and Z, then the second's and the third's, and a half of
    /// 0. The sixth is its number among those given. A walk reads a leaf's triangles in one place,
    /// where the mesh's own would be a load for the number, one for the indices and three for the
    /// corners.
    pub triangles: Vec<[u32; 6]>,
}

/// Builds the hierarchy over the triangles that each three of `indices` make of `positions`.
///
/// # Panics
///
/// - There's no triangle, or 2^28 of them or more.
/// - An index names no position.
pub fn triangles(positions: &[[u16; 3]], indices: &[u32]) -> Mesh {
    let _zone = gg_core::zone!();
    let (corners, _) = indices.as_chunks::<3>();
    let mut items: Vec<Item> = (corners.iter().enumerate())
        .map(|(index, corners)| {
            let [a, b, c] = corners.map(|corner| positions[corner as usize]);
            Item {
                bounds: Bounds {
                    least: [0, 1, 2].map(|axis| f32::from(a[axis].min(b[axis]).min(c[axis]))),
                    most: [0, 1, 2].map(|axis| f32::from(a[axis].max(b[axis]).max(c[axis]))),
                },
                index: index as u32,
            }
        })
        .collect();
    assert!(!items.is_empty(), "a mesh's hierarchy has a triangle");
    let raw = build(&mut items, LEAF_TRIANGLES, MESH_DEPTH);
    // The boxes' corners are counts, so they're whole and fit 16 bits.
    let halves = |low: f32, high: f32| low as u32 | (high as u32) << 16;
    let nodes = (raw.iter())
        .map(|node| {
            let Bounds { least, most } = node.bounds;
            [
                halves(least[0], least[1]),
                halves(least[2], most[0]),
                halves(most[1], most[2]),
                node.link,
            ]
        })
        .collect();
    let triangles = (items.iter())
        .map(|item| {
            let [a, b, c] = corners[item.index as usize].map(|corner| positions[corner as usize]);
            let halves = |low: u16, high: u16| u32::from(low) | u32::from(high) << 16;
            [
                halves(a[0], a[1]),
                halves(a[2], b[0]),
                halves(b[1], b[2]),
                halves(c[0], c[1]),
                halves(c[2], 0),
                item.index,
            ]
        })
        .collect();
    Mesh { nodes, triangles }
}

/// A mesh's hierarchy near its root: the subtrees a scene may open its instances into.
///
/// [`Mesh::top`] makes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Top {
    /// The root first. A node's two children are neighbors.
    nodes: Vec<TopNode>,
}

/// A node of a mesh's hierarchy that a [`Top`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TopNode {
    /// Its box, in the mesh's counts.
    least: [u16; 3],
    most: [u16; 3],
    /// Its link in its mesh's nodes.
    link: u32,
    /// Its first child among the top's nodes, or 0 where the top ends at it.
    children: u32,
}

/// A mesh node's box and link.
fn unpacked(node: [u32; 4]) -> ([u16; 3], [u16; 3], u32) {
    let [a, b, c, link] = node;
    let low = |word: u32| word as u16;
    let high = |word: u32| (word >> 16) as u16;
    ([low(a), high(a), low(b)], [high(b), low(c), high(c)], link)
}

impl Mesh {
    /// The hierarchy's top: up to `parts` subtrees that together hold every triangle.
    ///
    /// It opens the node with the largest box first, until there are `parts` or only leaves.
    pub fn top(&self, parts: usize) -> Top {
        let top = |index: u32| {
            let (least, most, link) = unpacked(self.nodes[index as usize]);
            TopNode {
                least,
                most,
                link,
                children: 0,
            }
        };
        // Half the area of a node's box: exact, so the order is the same everywhere.
        let area = |node: &TopNode| {
            let [x, y, z] = [0, 1, 2].map(|axis| u64::from(node.most[axis] - node.least[axis]));
            x * y + y * z + z * x
        };
        let mut nodes = vec![top(0)];
        let mut largest = BinaryHeap::from([(area(&nodes[0]), Reverse(0))]);
        let mut count = 1;
        while count < parts {
            let Some((_, Reverse(at))) = largest.pop() else {
                break;
            };
            let link = nodes[at].link;
            if link & LEAF != 0 {
                continue;
            }
            nodes[at].children = nodes.len() as u32;
            for child in [link, link + 1] {
                let child = top(child);
                largest.push((area(&child), Reverse(nodes.len())));
                nodes.push(child);
            }
            count += 1;
        }
        Top { nodes }
    }
}

impl Top {
    /// Whether the mesh's box is finite in the world, as floats, for an instance that
    /// `world_from_counts` places. [`scene`] takes no other instance.
    pub fn finite(&self, world_from_counts: &DMat4) -> bool {
        let (least, most) = corners(world_from_counts, &self.nodes[0]);
        least.as_vec3().is_finite() && most.as_vec3().is_finite()
    }
}

/// The least and most corners of the box around `node`'s box as `to_from_counts` places it.
fn corners(to_from_counts: &DMat4, node: &TopNode) -> (DVec3, DVec3) {
    let (mut least, mut most) = (DVec3::INFINITY, DVec3::NEG_INFINITY);
    for corner in 0..8 {
        let at = |axis: usize| {
            let end = if corner >> axis & 1 == 0 {
                node.least
            } else {
                node.most
            };
            f64::from(end[axis])
        };
        let placed = to_from_counts.transform_point3(DVec3::new(at(0), at(1), at(2)));
        least = least.min(placed);
        most = most.max(placed);
    }
    (least, most)
}

/// An instance of a mesh in a scene.
#[derive(Clone, Copy, Debug)]
pub struct Placed<'a> {
    /// Its mesh's.
    pub top: &'a Top,
    /// From its mesh's counts to the world. Its box in the world is finite ([`Top::finite`]).
    pub world_from_counts: DMat4,
    /// Two bits that each of its parts carries, for the shader.
    pub bits: u32,
}

/// The most instances a scene holds: a part's first word has 30 bits for its instance.
pub const MOST_INSTANCES: usize = 1 << 30;

/// The middle of a hierarchy's counts, along each axis.
const MIDDLE: f64 = 32767.5;

/// How many of a scene's largest instances it tries the axes of.
const TURNS_TRIED: usize = 8;

/// A scene's instances as a shader's rays find them.
///
/// The hierarchy is over parts. A part is a subtree of an instance's mesh: the whole mesh, or
/// where the scene opened the instance, one of several that together hold it. A ray then enters
/// only the parts of an instance near it, where instances' boxes overlap.
///
/// The scene's counts are the world turned, scaled alike along every axis, and moved. They're
/// turned to the axes of one of the largest instances where that makes the instances' boxes
/// smaller: a box turned from its axes is loose around what it holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    /// Its nodes, the root first, as [`Mesh::nodes`] are, their boxes in the scene's counts:
    /// `Node` in gg-renderer's `shaders/trace.slang`.
    ///
    /// A leaf holds one part: its link is [`LEAF`] and the part's index in `parts`. A box is out
    /// by a count or more on every side, so that it holds its part however a shader rounds a ray
    /// into the scene's counts and the mesh's.
    ///
    /// Without instances, there's no node: a slab test finds no box that no ray crosses.
    pub nodes: Vec<[u32; 4]>,
    /// The parts, in the leaves' order.
    ///
    /// A part's first word is its instance's index in the low 30 bits and its instance's
    /// [`Placed::bits`] in the top two. Its second is its subtree's root's link in its mesh's
    /// nodes.
    pub parts: Vec<[u32; 2]>,
    /// From the world to the scene's counts: `rows * (world - center) + 32767.5`.
    pub center: [f32; 3],
    pub rows: [[f32; 3]; 3],
}

/// Builds into `scene` the hierarchy over `placed`'s instances, opened into `most_parts` parts at
/// most.
///
/// It opens the part with the largest box first, into the two its mesh's [`Top`] splits it into,
/// until there are `most_parts`, or no part its top splits. There's a part an instance at least,
/// and 2^[`SCENE_DEPTH`] parts at most.
///
/// # Panics
///
/// - There are more than [`MOST_INSTANCES`] instances.
/// - There are more than 2^[`SCENE_DEPTH`] instances.
pub fn scene(placed: &[Placed<'_>], most_parts: usize, scene: &mut Scene) {
    let _zone = gg_core::zone!();
    scene.nodes.clear();
    scene.parts.clear();
    scene.center = [0.0; 3];
    scene.rows = [[0.0; 3]; 3];
    if placed.is_empty() {
        return;
    }
    assert!(
        placed.len() <= MOST_INSTANCES,
        "a scene's hierarchy is of up to 2^30 instances, not {}",
        placed.len()
    );
    let most_parts = most_parts.min(1 << SCENE_DEPTH);
    let turn = turn(placed);
    // The instances' boxes in the turned world, and how far each is out so that it holds what a
    // shader's rounding moves: by more than a ray rounds into its mesh's counts by.
    let mut all = (DVec3::INFINITY, DVec3::NEG_INFINITY);
    let pads: Vec<f64> = (placed.iter())
        .map(|placed| {
            let root = &placed.top.nodes[0];
            let (least, most) = corners(&(turn * placed.world_from_counts), root);
            all = (all.0.min(least), all.1.max(most));
            let (least, most) = corners(&placed.world_from_counts, root);
            let size = (most - least).max_element();
            let far = least.abs().max(most.abs()).max_element();
            size * 1.0e-5 + far * 1.0e-6
        })
        .collect();
    // The boxes take counts 4 to 65531 along the widest axis, which leaves counts around them
    // for the boxes' margins.
    let widest = (all.1 - all.0).max_element();
    let scale = if widest > 0.0 { 65527.0 / widest } else { 1.0 };
    let center = (turn.inverse().transform_point3((all.0 + all.1) * 0.5)).as_vec3();
    let rows = (DMat3::from_mat4(turn) * scale).as_mat3().transpose();
    scene.center = center.to_array();
    scene.rows = rows.to_cols_array_2d();
    // From each instance's counts to the scene's, by the floats a shader takes: what's left to
    // round is the shader's own.
    let scene_from_world = DMat4::from_translation(DVec3::splat(MIDDLE))
        * DMat4::from_mat3(rows.transpose().as_dmat3())
        * DMat4::from_translation(-center.as_dvec3());
    let item_of = |&(instance, node): &(u32, u32), at: usize| {
        let placed = &placed[instance as usize];
        let scene_from_counts = scene_from_world * placed.world_from_counts;
        let (least, most) = corners(&scene_from_counts, &placed.top.nodes[node as usize]);
        let pad = pads[instance as usize] * scale;
        Item {
            bounds: Bounds {
                least: (least - pad).as_vec3().to_array(),
                most: (most + pad).as_vec3().to_array(),
            },
            index: at as u32,
        }
    };
    // Each part's instance and its node in the instance's top, by the part's item's index.
    let mut parts: Vec<(u32, u32)> = Vec::with_capacity(placed.len());
    let mut items: Vec<Item> = Vec::with_capacity(placed.len());
    // The parts by their boxes' areas. A float that isn't negative sorts as its bits do.
    let mut largest: BinaryHeap<(u32, Reverse<usize>)> =
        BinaryHeap::with_capacity(parts.capacity());
    for instance in 0..placed.len() {
        let part = (instance as u32, 0);
        let item = item_of(&part, instance);
        largest.push((item.bounds.half_area().to_bits(), Reverse(instance)));
        parts.push(part);
        items.push(item);
    }
    while parts.len() < most_parts {
        let Some((_, Reverse(at))) = largest.pop() else {
            break;
        };
        let (instance, node) = parts[at];
        let children = placed[instance as usize].top.nodes[node as usize].children;
        if children == 0 {
            continue;
        }
        // The first child takes the part's place, and the second is a part more.
        let end = parts.len();
        parts[at] = (instance, children);
        parts.push((instance, children + 1));
        items[at] = item_of(&parts[at], at);
        items.push(item_of(&parts[end], end));
        for at in [at, end] {
            largest.push((items[at].bounds.half_area().to_bits(), Reverse(at)));
        }
    }
    let raw = build(&mut items, 1, SCENE_DEPTH);
    scene.parts.extend(items.iter().map(|item| {
        let (instance, node) = parts[item.index as usize];
        let placed = &placed[instance as usize];
        [
            instance | placed.bits << 30,
            placed.top.nodes[node as usize].link,
        ]
    }));
    let low = |at: f32| (f64::from(at).floor() - 1.0).clamp(0.0, 65535.0) as u32;
    let high = |at: f32| (f64::from(at).ceil() + 1.0).clamp(0.0, 65535.0) as u32;
    scene.nodes.extend(raw.iter().map(|raw| {
        let [x, y, z] = raw.bounds.least.map(low);
        let [u, v, w] = raw.bounds.most.map(high);
        // A leaf holds one item, so its link is `LEAF` and where the item is.
        [x | y << 16, z | u << 16, v | w << 16, raw.link]
    }));
}

/// The turn of the world, a rotation, that a scene of `placed` builds its hierarchy in.
///
/// It's the turn to the axes of one of the [`TURNS_TRIED`] instances with the largest boxes, or
/// none: whichever makes the instances' boxes' areas sum least. No turn wins a near tie, and
/// then the earliest instance.
fn turn(placed: &[Placed<'_>]) -> DMat4 {
    // Half the extents of each instance's root's box, and its transform's three axes.
    let half = |placed: &Placed<'_>| {
        let root = &placed.top.nodes[0];
        DVec3::from_array([0, 1, 2].map(|axis| f64::from(root.most[axis] - root.least[axis]) * 0.5))
    };
    // The sum of the instances' boxes' half areas in the world turned by `turn`.
    let cost = |turn: &DMat3| -> f64 {
        (placed.iter())
            .map(|placed| {
                let axes = *turn * DMat3::from_mat4(placed.world_from_counts);
                let half = half(placed);
                let reach = axes.x_axis.abs() * half.x
                    + axes.y_axis.abs() * half.y
                    + axes.z_axis.abs() * half.z;
                reach.x * reach.y + reach.y * reach.z + reach.z * reach.x
            })
            .sum()
    };
    // The largest instances, by their boxes as their own axes have them.
    let size = |placed: &Placed<'_>| {
        let axes = DMat3::from_mat4(placed.world_from_counts);
        let reach = DVec3::new(
            axes.x_axis.length(),
            axes.y_axis.length(),
            axes.z_axis.length(),
        ) * half(placed);
        reach.x * reach.y + reach.y * reach.z + reach.z * reach.x
    };
    let mut largest: Vec<(f64, usize)> = (placed.iter().enumerate())
        .map(|(index, placed)| (size(placed), index))
        .collect();
    let tried = TURNS_TRIED.min(largest.len());
    largest.select_nth_unstable_by(tried - 1, |a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    largest.truncate(tried);
    largest.sort_unstable_by_key(|&(_, index)| index);
    let mut best = (cost(&DMat3::IDENTITY), DMat3::IDENTITY);
    for &(_, index) in &largest {
        // The instance's axes, squared up: the turn to them is their inverse, their transpose.
        let axes = DMat3::from_mat4(placed[index].world_from_counts);
        let x = axes.x_axis.normalize_or_zero();
        let y = (axes.y_axis - x * x.dot(axes.y_axis)).normalize_or_zero();
        let z = x.cross(y);
        if !(x.length() > 0.5 && y.length() > 0.5) {
            continue;
        }
        let turn = DMat3::from_cols(x, y, z).transpose();
        let cost = cost(&turn);
        if cost < best.0 * 0.99 {
            best = (cost, turn);
        }
    }
    DMat4::from_mat3(best.1)
}

/// In a built leaf's link: where its first item is.
const FIRST: u32 = (1 << 28) - 1;

/// What a build sorts: a box, and its number among those given.
#[derive(Clone, Copy)]
struct Item {
    bounds: Bounds,
    index: u32,
}

impl Item {
    /// Twice its box's center along `axis`: splits only compare centers.
    fn center(&self, axis: usize) -> f32 {
        self.bounds.least[axis] + self.bounds.most[axis]
    }
}

/// A built node: its box, and its link as [`Mesh::nodes`] says, the items in their built order.
struct Raw {
    bounds: Bounds,
    link: u32,
}

/// A node still to build: the items from `first` to `end`, at `depth`.
struct Task {
    node: usize,
    first: usize,
    end: usize,
    depth: u32,
}

/// Builds the hierarchy over `items`, sorting them into its leaves' order.
///
/// A leaf holds up to `leaf` items, and no node is deeper than `depth`.
///
/// # Panics
///
/// If there's no item, 2^28 of them or more, or more than a hierarchy of that depth holds.
fn build(items: &mut [Item], leaf: usize, depth: u32) -> Vec<Raw> {
    assert!(
        !items.is_empty() && items.len() <= FIRST as usize,
        "a hierarchy is of 1 to 2^28 - 1 items, not {}",
        items.len()
    );
    assert!(
        items.len() <= held(leaf, depth),
        "{} items don't fit leaves of {leaf} at depth {depth}",
        items.len()
    );
    let empty = || Raw {
        bounds: Bounds::EMPTY,
        link: 0,
    };
    let mut nodes = Vec::with_capacity(items.len().div_ceil(leaf) * 2);
    nodes.push(empty());
    let mut tasks = vec![Task {
        node: 0,
        first: 0,
        end: items.len(),
        depth: 0,
    }];
    while let Some(task) = tasks.pop() {
        let items = &mut items[task.first..task.end];
        let mut bounds = Bounds::EMPTY;
        let mut centers = Bounds::EMPTY;
        for item in items.iter() {
            bounds.join(&item.bounds);
            centers.add([0, 1, 2].map(|axis| item.center(axis)));
        }
        nodes[task.node].bounds = bounds;
        let count = items.len();
        if count <= leaf {
            nodes[task.node].link = LEAF | (count as u32 - 1) << 28 | task.first as u32;
            continue;
        }
        // What each child holds at most. The node holds no more than twice that, as each split
        // keeps to it from the root down.
        let room = held(leaf, depth - task.depth - 1);
        let middle = split(items, &centers)
            .filter(|&middle| middle.max(count - middle) <= room)
            .unwrap_or_else(|| halve(items, &centers));
        let child = nodes.len();
        nodes[task.node].link = child as u32;
        nodes.push(empty());
        nodes.push(empty());
        let depth = task.depth + 1;
        tasks.push(Task {
            node: child + 1,
            first: task.first + middle,
            end: task.end,
            depth,
        });
        tasks.push(Task {
            node: child,
            first: task.first,
            end: task.first + middle,
            depth,
        });
    }
    nodes
}

/// How many items a hierarchy `depth` deep holds in leaves of `leaf`.
fn held(leaf: usize, depth: u32) -> usize {
    1usize
        .checked_shl(depth)
        .and_then(|leaves| leaves.checked_mul(leaf))
        .unwrap_or(usize::MAX)
}

/// The items of a bin, counted, and the box of their boxes.
#[derive(Clone, Copy)]
struct Bin {
    count: usize,
    bounds: Bounds,
}

/// Sorts `items` to either side of the split that costs least, and returns how many came first.
///
/// `centers` is the box of twice their centers. A side's cost is its box's area times its count.
/// `None`, with the items left as they were, if every center is the same.
fn split(items: &mut [Item], centers: &Bounds) -> Option<usize> {
    let empty = Bin {
        count: 0,
        bounds: Bounds::EMPTY,
    };
    // Bins per unit along each axis; 0 for an axis all centers share.
    let scale = [0, 1, 2].map(|axis| {
        let extent = centers.most[axis] - centers.least[axis];
        if extent > 0.0 {
            BINS as f32 / extent
        } else {
            0.0
        }
    });
    let bin_of = |item: &Item, axis: usize| {
        let along = (item.center(axis) - centers.least[axis]) * scale[axis];
        (along as usize).min(BINS - 1)
    };
    let mut bins = [[empty; BINS]; 3];
    for item in items.iter() {
        for (axis, bins) in bins.iter_mut().enumerate() {
            let bin = &mut bins[bin_of(item, axis)];
            bin.count += 1;
            bin.bounds.join(&item.bounds);
        }
    }
    // The least cost, its axis, and its first bin on the second side.
    let mut best: Option<(f32, usize, usize)> = None;
    for (axis, bins) in bins.iter().enumerate() {
        if scale[axis] == 0.0 {
            continue;
        }
        // The cost of the bins from each on.
        let mut after = [0.0; BINS];
        let mut side = empty;
        for at in (1..BINS).rev() {
            side.count += bins[at].count;
            side.bounds.join(&bins[at].bounds);
            after[at] = side.bounds.half_area() * side.count as f32;
        }
        let mut side = empty;
        for at in 1..BINS {
            side.count += bins[at - 1].count;
            side.bounds.join(&bins[at - 1].bounds);
            if side.count == 0 || side.count == items.len() {
                continue;
            }
            let cost = side.bounds.half_area() * side.count as f32 + after[at];
            if best.is_none_or(|(least, ..)| cost < least) {
                best = Some((cost, axis, at));
            }
        }
    }
    let (_, axis, at) = best?;
    let (mut first, mut end) = (0, items.len());
    while first < end {
        if bin_of(&items[first], axis) < at {
            first += 1;
        } else {
            end -= 1;
            items.swap(first, end);
        }
    }
    Some(first)
}

/// Sorts `items` to either side of their median along the axis their centers span most, and
/// returns how many came first: half of them, rounded down.
fn halve(items: &mut [Item], centers: &Bounds) -> usize {
    let extent = |axis: usize| centers.most[axis] - centers.least[axis];
    let axis = (0..3)
        .max_by(|&a, &b| extent(a).total_cmp(&extent(b)))
        .expect("an axis");
    let middle = items.len() / 2;
    items.select_nth_unstable_by(middle, |a, b| a.center(axis).total_cmp(&b.center(axis)));
    middle
}

#[cfg(test)]
mod tests;
