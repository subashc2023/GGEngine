use gg_core::math::{DQuat, Vec3, libm};

use super::*;

/// Maximum links a walk keeps on its stack: up to 3 per 4-wide level across both hierarchies.
const MOST_LINKS: usize = 3 * (SCENE_DEPTH + MESH_DEPTH) as usize;

/// Numbers from 0 to below 1, the same each run (PCG's 32-bit generator).
struct Random(u64);

impl Random {
    fn next(&mut self) -> f32 {
        self.0 = (self.0)
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let xored = (((self.0 >> 18) ^ self.0) >> 27) as u32;
        let word = xored.rotate_right((self.0 >> 59) as u32);
        (word >> 8) as f32 / 16_777_216.0
    }
}

/// `count` small triangles scattered through the positions' counts.
fn scattered(count: usize) -> (Vec<[u16; 3]>, Vec<u32>) {
    let mut random = Random(7);
    let mut positions = Vec::new();
    for _ in 0..count {
        let corner = [0; 3].map(|_| random.next() * 60000.0);
        for _ in 0..3 {
            positions.push(corner.map(|at| (at + random.next() * 5000.0) as u16));
        }
    }
    let indices = (0..count as u32 * 3).collect();
    (positions, indices)
}

/// Walks `mesh` from 4-wide `node` at `depth`, whose parent's box is `around`.
///
/// Checks that non-empty slots are contiguous, empty slots have zero bounds, each box is within
/// its parent's, and each triangle is within its leaf's. Counts each triangle found in `found`,
/// and returns the deepest leaf's 4-wide depth.
fn walked(
    mesh: &Mesh,
    positions: &[[u16; 3]],
    indices: &[u32],
    node: usize,
    depth: u32,
    around: ([u16; 3], [u16; 3]),
    found: &mut [u32],
) -> u32 {
    let packed_node = &mesh.nodes[node];
    let mut deepest = depth;
    let mut non_empty = 0usize;
    let mut seen_empty = false;
    for slot in 0..4 {
        let (least, most, link) = unpacked_slot(packed_node, slot);
        if link == EMPTY {
            seen_empty = true;
            assert_eq!(least, [0; 3], "empty slot {slot} of node {node} least");
            assert_eq!(most, [0; 3], "empty slot {slot} of node {node} most");
            continue;
        }
        assert!(
            !seen_empty,
            "non-empty slot {slot} follows EMPTY in node {node}"
        );
        non_empty += 1;
        for axis in 0..3 {
            assert!(
                around.0[axis] <= least[axis] && most[axis] <= around.1[axis],
                "node {node} slot {slot}'s box leaves its parent's"
            );
        }
        if link & LEAF == 0 {
            let child_depth = walked(
                mesh,
                positions,
                indices,
                link as usize,
                depth + 1,
                (least, most),
                found,
            );
            deepest = deepest.max(child_depth);
            continue;
        }
        let count = ((link >> 28) & 7) as usize + 1;
        assert!(count <= LEAF_TRIANGLES);
        let first = (link & FIRST) as usize;
        for packed in &mesh.triangles[first..first + count] {
            let [a, b, c, d, e, triangle] = *packed;
            let low = |word: u32| word as u16;
            let high = |word: u32| (word >> 16) as u16;
            let corners = [
                [low(a), high(a), low(b)],
                [high(b), low(c), high(c)],
                [low(d), high(d), low(e)],
            ];
            assert_eq!(high(e), 0);
            found[triangle as usize] += 1;
            for corner in 0..3 {
                let position = positions[indices[triangle as usize * 3 + corner] as usize];
                assert_eq!(
                    corners[corner], position,
                    "triangle {triangle}'s corner {corner}"
                );
                for axis in 0..3 {
                    assert!(
                        least[axis] <= position[axis] && position[axis] <= most[axis],
                        "triangle {triangle} leaves its leaf's box"
                    );
                }
            }
        }
        deepest = deepest.max(depth + 1);
    }
    if node == 0 && non_empty == 1 {
        assert!(
            packed_node[12] & LEAF != 0,
            "single-slot root must hold a leaf"
        );
    } else {
        assert!(
            (2..=4).contains(&non_empty),
            "node {node} has {non_empty} non-empty slots"
        );
    }
    deepest
}

#[test]
fn a_mesh_holds_each_triangle_once_within_its_boxes() {
    for count in [1, 2, 3, 4, 5, 8, 9, 1000] {
        let (positions, indices) = scattered(count);
        let mesh = triangles(&positions, &indices);
        let mut found = vec![0; count];
        let whole = ([0; 3], [u16::MAX; 3]);
        let depth = walked(&mesh, &positions, &indices, 0, 0, whole, &mut found);
        assert!(depth <= MESH_DEPTH, "{count} triangles: depth {depth}");
        assert!(found.iter().all(|&times| times == 1), "{count} triangles");
        // By level, it's the same tree, and a node's children are all in the next level.
        let mut leveled = mesh.clone();
        let starts = leveled.by_level();
        assert_eq!(leveled.nodes.len(), mesh.nodes.len());
        assert_eq!(starts.last(), Some(&(mesh.nodes.len() as u32)));
        found.fill(0);
        let same = walked(&leveled, &positions, &indices, 0, 0, whole, &mut found);
        assert_eq!(same, depth);
        assert!(found.iter().all(|&times| times == 1), "{count} triangles");
        for level in starts.windows(2) {
            for node in &leveled.nodes[level[0] as usize..level[1] as usize] {
                for &link in node[12..].iter().filter(|&link| link & LEAF == 0) {
                    let next = starts.iter().filter(|&&start| start <= link).count() - 1;
                    assert_eq!(starts[next - 1], level[0], "{count} triangles");
                }
            }
        }
    }
}

#[test]
fn triangles_at_one_place_split_at_the_median() {
    // Every center is the same, so no bin splits them; 64 triangles halve into 8 leaves of 8.
    let positions = [[5, 5, 5], [9, 5, 5], [5, 9, 5]];
    let indices: Vec<u32> = (0..64).flat_map(|_| [0, 1, 2]).collect();
    let mesh = triangles(&positions, &indices);
    let mut found = vec![0; 64];
    let whole = ([0; 3], [u16::MAX; 3]);
    let depth = walked(&mesh, &positions, &indices, 0, 0, whole, &mut found);
    assert_eq!(depth, 2, "8 leaves of 8 collapse to 4-wide depth 2");
    assert!(found.iter().all(|&times| times == 1));
}

#[test]
fn sah_leaf_early_out_keeps_quad_as_one_leaf() {
    // A diagonal 2-triangle quad (identical box centers): stays a single 2-triangle leaf.
    let quad_positions = [[100, 100, 0], [200, 100, 0], [200, 200, 0], [100, 200, 0]];
    let quad_indices = [0, 1, 2, 0, 2, 3];
    let quad = triangles(&quad_positions, &quad_indices);
    assert_eq!(quad.nodes.len(), 1);
    assert_eq!(quad.nodes[0][12], LEAF | (1 << 28));
    assert_eq!(&quad.nodes[0][13..16], &[EMPTY; 3]);

    // Two adjacent triangles with distinct centers where splitting costs 10000 >= 7500 (max_cost):
    // SAH early-out keeps them in one leaf without partitioning.
    let adjacent_positions = [
        [0, 0, 0],
        [50, 0, 0],
        [25, 100, 0],
        [50, 0, 0],
        [100, 0, 0],
        [75, 100, 0],
    ];
    let adjacent_indices = [0, 1, 2, 3, 4, 5];
    let adjacent = triangles(&adjacent_positions, &adjacent_indices);
    assert_eq!(adjacent.nodes.len(), 1);
    assert_eq!(adjacent.nodes[0][12], LEAF | (1 << 28));
    assert_eq!(&adjacent.nodes[0][13..16], &[EMPTY; 3]);
    assert_eq!(adjacent.triangles[0][5], 0);
    assert_eq!(adjacent.triangles[1][5], 1);

    // Two tiny triangles far apart: split cost (200) < max_cost (~765075), so SAH splits them.
    let apart_positions = [
        [0, 0, 0],
        [10, 0, 0],
        [0, 10, 0],
        [1000, 1000, 0],
        [1010, 1000, 0],
        [1000, 1010, 0],
    ];
    let apart_indices = [0, 1, 2, 3, 4, 5];
    let apart = triangles(&apart_positions, &apart_indices);
    assert_eq!(apart.nodes.len(), 1);
    assert!(apart.nodes[0][12] & LEAF != 0 && apart.nodes[0][12] != EMPTY);
    assert!(apart.nodes[0][13] & LEAF != 0 && apart.nodes[0][13] != EMPTY);
    assert_eq!(&apart.nodes[0][14..16], &[EMPTY; 2]);
}

/// The deepest node under `node`, at `depth`, and how many items the leaves under it hold.
fn measured(nodes: &[Raw], node: usize, depth: u32) -> (u32, usize) {
    let link = nodes[node].link;
    if link & LEAF != 0 {
        return (depth, ((link >> 28) & 7) as usize + 1);
    }
    let (first, held) = measured(nodes, link as usize, depth + 1);
    let (second, more) = measured(nodes, link as usize + 1, depth + 1);
    (first.max(second), held + more)
}

/// The deepest leaf under 4-wide `node` at `depth`, and how many items the leaves under it hold.
fn measured_bvh4(nodes: &[[u32; 16]], node: usize, depth: u32) -> (u32, usize) {
    let mut deepest = depth;
    let mut held = 0;
    for slot in 0..4 {
        let link = nodes[node][12 + slot];
        if link == EMPTY {
            continue;
        }
        if link & LEAF != 0 {
            deepest = deepest.max(depth + 1);
            held += ((link >> 28) & 7) as usize + 1;
        } else {
            let (child_depth, child_held) = measured_bvh4(nodes, link as usize, depth + 1);
            deepest = deepest.max(child_depth);
            held += child_held;
        }
    }
    (deepest, held)
}

#[test]
fn no_node_is_deeper_than_asked() {
    // Each box is twice as far out as the one before. The cheapest split takes a few boxes off
    // the far end, so the hierarchy is far deeper than the 6 that 64 boxes need.
    let boxes = |count: usize| -> Vec<Item> {
        let mut at = 0.5;
        (0..count)
            .map(|index| {
                at *= 2.0;
                Item {
                    bounds: Bounds {
                        least: [at, 0.0, 0.0],
                        most: [at * 1.5, 1.0, 1.0],
                    },
                    index: index as u32,
                }
            })
            .collect()
    };
    let built = |items: &mut [Item], depth: u32| {
        let (mut nodes, mut tasks) = (Vec::new(), Vec::new());
        build(items, 1, depth, &mut nodes, &mut tasks);
        nodes
    };
    let mut items = boxes(64);
    let (deepest, held) = measured(&built(&mut items, 64), 0, 0);
    assert!(deepest > 12, "unbounded, it's {deepest} deep");
    assert_eq!(held, 64);
    for depth in [6, 7, 10] {
        let mut items = boxes(64);
        let (deepest, held) = measured(&built(&mut items, depth), 0, 0);
        assert!(deepest <= depth, "{deepest} deep, past {depth}");
        assert_eq!(held, 64);
        let mut order: Vec<u32> = items.iter().map(|item| item.index).collect();
        order.sort_unstable();
        assert!(order.iter().copied().eq(0..64));
    }
}

#[test]
fn collapse_never_exceeds_depth_bound() {
    // Exponentially spaced boxes force unbalanced binary splits; collapsing must stay within
    // `depth4` for every valid target depth.
    let make_items = |count: usize| -> Vec<Item> {
        let mut at = 1.0f32;
        (0..count)
            .map(|index| {
                at *= 1.3;
                Item {
                    bounds: Bounds {
                        least: [at, 0.0, 0.0],
                        most: [at * 1.1, 1.0, 1.0],
                    },
                    index: index as u32,
                }
            })
            .collect()
    };
    let quantize = |_: &Bounds| ([0, 0, 0], [1, 1, 1]);
    for depth4 in [4, 5, 8] {
        let mut items = make_items(256);
        let (mut raw, mut tasks) = (Vec::new(), Vec::new());
        build(&mut items, 1, 2 * depth4, &mut raw, &mut tasks);
        let (mut heights, mut collapse_tasks, mut out) = (Vec::new(), Vec::new(), Vec::new());
        collapse(
            &raw,
            depth4,
            quantize,
            &mut heights,
            &mut collapse_tasks,
            &mut out,
        );
        let (deepest, held) = measured_bvh4(&out, 0, 0);
        assert!(deepest <= depth4, "{deepest} deep, past {depth4}");
        assert_eq!(held, 256);
    }

    // Adversarial urgent-pass test: a tiny-area left spine of binary height 5 alongside a
    // huge-area right subtree of height 2, with depth4 = 3 (limit = 4 at root). Pure greedy-area
    // collapse would expand only the huge right subtree and leave the left spine at height 5
    // (requiring 3 more 4-wide levels = total depth 4 > 3). The urgent pass expands the spine
    // first so the collapsed depth stays <= 3.
    let tiny = Bounds {
        least: [0.0, 0.0, 0.0],
        most: [1.0, 1.0, 1.0],
    };
    let huge = Bounds {
        least: [0.0, 0.0, 0.0],
        most: [1000.0, 1000.0, 1000.0],
    };
    let mut raw = vec![Raw {
        bounds: huge,
        link: 1,
    }];
    // Node 1 (left, height 5) and Node 2 (right, height 2).
    raw.push(Raw {
        bounds: tiny,
        link: 3,
    });
    raw.push(Raw {
        bounds: huge,
        link: 13,
    });
    // Left spine: internal nodes 3, 5, 7, 9 with leaf siblings 4, 6, 8, 10, ending at leaves 11, 12.
    let mut leaf_id = 0u32;
    for step in 0..4 {
        let next = 3 + (step + 1) * 2;
        raw.push(Raw {
            bounds: tiny,
            link: next,
        });
        raw.push(Raw {
            bounds: tiny,
            link: LEAF | leaf_id,
        });
        leaf_id += 1;
    }
    raw.push(Raw {
        bounds: tiny,
        link: LEAF | leaf_id,
    });
    leaf_id += 1;
    raw.push(Raw {
        bounds: tiny,
        link: LEAF | leaf_id,
    });
    leaf_id += 1;
    // Right subtree at 13, 14 -> leaves 15, 16, 17, 18.
    raw.push(Raw {
        bounds: huge,
        link: 15,
    });
    raw.push(Raw {
        bounds: huge,
        link: 17,
    });
    for _ in 0..4 {
        raw.push(Raw {
            bounds: huge,
            link: LEAF | leaf_id,
        });
        leaf_id += 1;
    }
    let (mut heights, mut collapse_tasks, mut out) = (Vec::new(), Vec::new(), Vec::new());
    collapse(
        &raw,
        3,
        quantize,
        &mut heights,
        &mut collapse_tasks,
        &mut out,
    );
    let (deepest, held) = measured_bvh4(&out, 0, 0);
    assert!(deepest <= 3, "urgent pass failed: depth {deepest}");
    assert_eq!(held, leaf_id as usize);

    // Skewed mesh & scene stay within MESH_DEPTH and SCENE_DEPTH.
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for i in 0..400u32 {
        let x = ((i * i) / 3).min(65530) as u16;
        let base = positions.len() as u32;
        positions.push([x, 0, 0]);
        positions.push([x + 2, 1, 0]);
        positions.push([x, 2, 1]);
        indices.extend([base, base + 1, base + 2]);
    }
    let mesh = triangles(&positions, &indices);
    let mut found = vec![0; 400];
    let mesh_depth = walked(
        &mesh,
        &positions,
        &indices,
        0,
        0,
        ([0; 3], [u16::MAX; 3]),
        &mut found,
    );
    assert!(mesh_depth <= MESH_DEPTH);
    assert!(found.iter().all(|&times| times == 1));

    let top = mesh.top(1);
    let placed_list: Vec<Placed<'_>> = (0..128)
        .map(|i| Placed {
            top: &top,
            world_from_counts: DMat4::from_translation(DVec3::new((i * i) as f64, 0.0, 0.0))
                * DMat4::from_scale(DVec3::splat(1.0e-5)),
            bits: 0,
        })
        .collect();
    let mut built_scene = Scene::default();
    scene(
        placed_list.len(),
        |i| placed_list[i],
        placed_list.len(),
        &mut built_scene,
    );
    let (scene_depth, scene_held) = measured_bvh4(&built_scene.nodes, 0, 0);
    assert!(scene_depth <= SCENE_DEPTH);
    assert_eq!(scene_held, 128);
}

#[test]
#[should_panic(expected = "don't fit")]
fn more_items_than_a_depth_holds_panic() {
    let (positions, indices) = scattered(9);
    let mut items: Vec<Item> = (0..9)
        .map(|index| Item {
            bounds: Bounds {
                least: positions[indices[index * 3] as usize].map(f32::from),
                most: positions[indices[index * 3] as usize].map(f32::from),
            },
            index: index as u32,
        })
        .collect();
    build(&mut items, 1, 3, &mut Vec::new(), &mut Vec::new());
}

/// Counts in `found` each triangle under `link` of `mesh`.
fn gathered(mesh: &Mesh, link: u32, found: &mut [u32]) {
    if link & LEAF == 0 {
        for slot in 0..4 {
            let child = mesh.nodes[link as usize][12 + slot];
            if child != EMPTY {
                gathered(mesh, child, found);
            }
        }
        return;
    }
    let first = (link & FIRST) as usize;
    for triangle in &mesh.triangles[first..=first + ((link >> 28) & 7) as usize] {
        found[triangle[5] as usize] += 1;
    }
}

#[test]
fn a_tops_parts_hold_each_triangle_once() {
    let (positions, indices) = scattered(1000);
    let mesh = triangles(&positions, &indices);
    for parts in [1, 2, 7, 64, 100_000] {
        let top = mesh.top(parts);
        let mut ends = Vec::new();
        let mut pending = vec![0usize];
        let mut visited = vec![false; top.nodes.len()];
        while let Some(at) = pending.pop() {
            assert!(!visited[at], "node {at} reached twice");
            visited[at] = true;
            let node = &top.nodes[at];
            if node.child_count == 0 {
                assert_eq!(node.children, 0);
                ends.push(node);
            } else {
                assert!((2..=4).contains(&node.child_count));
                let first = node.children as usize;
                pending.extend(first..first + usize::from(node.child_count));
            }
        }
        assert!(visited.iter().all(|&seen| seen), "unreachable top node");
        assert!(ends.len() <= parts, "{} parts of {parts}", ends.len());
        let mut found = vec![0; 1000];
        for end in &ends {
            gathered(&mesh, end.link, &mut found);
        }
        assert!(found.iter().all(|&times| times == 1), "{parts} parts");
        if parts == 100_000 {
            assert!(
                ends.iter().all(|end| end.link & LEAF != 0),
                "opened to leaves"
            );
        }
    }

    // Single-leaf mesh: `top.nodes[0]` directly carries its leaf link.
    let single_positions = [[10, 20, 30], [40, 20, 30], [10, 50, 30]];
    let single_mesh = triangles(&single_positions, &[0, 1, 2]);
    let single_top = single_mesh.top(16);
    assert_eq!(single_top.nodes.len(), 1);
    assert!(single_top.nodes[0].link & LEAF != 0);
    assert_eq!(single_top.nodes[0].child_count, 0);
    assert_eq!(single_top.nodes[0].least, [10, 20, 30]);
    assert_eq!(single_top.nodes[0].most, [40, 50, 30]);
    let mut single_found = [0; 1];
    gathered(&single_mesh, single_top.nodes[0].link, &mut single_found);
    assert_eq!(single_found, [1]);
}

/// A mesh's positions and indices.
type Source = (Vec<[u16; 3]>, Vec<u32>);

/// An instance's mesh's index, its transform from the mesh's counts to the world, and its bits.
type Instance = (usize, DMat4, u32);

/// Two meshes and five instances of them, moved, turned and scaled.
fn placed() -> (Vec<Source>, Vec<Instance>) {
    let sources = vec![scattered(600), scattered(90)];
    let place = |turn: f64, scale: f64, to: [f64; 3]| {
        DMat4::from_scale_rotation_translation(
            DVec3::splat(scale),
            DQuat::from_rotation_y(turn) * DQuat::from_rotation_x(turn * 0.3),
            DVec3::from_array(to),
        )
    };
    let instances = vec![
        (0, place(0.0, 1.0e-3, [0.0, 0.0, 0.0]), 0),
        (0, place(0.7, 2.0e-3, [30.0, -5.0, 10.0]), 1),
        (1, place(-1.9, 5.0e-4, [10.0, 20.0, 40.0]), 2),
        (1, place(0.2, 1.0e-3, [20.0, 30.0, 20.0]), 3),
        (0, place(3.0, 1.0e-4, [-4.0, 60.0, 5.0]), 0),
    ];
    (sources, instances)
}

/// The scene of `instances` of `meshes`, opened into `most_parts` at most.
fn scene_of(meshes: &[Mesh], instances: &[Instance], most_parts: usize) -> Scene {
    let tops: Vec<Top> = meshes.iter().map(|mesh| mesh.top(16)).collect();
    let placed: Vec<Placed<'_>> = (instances.iter())
        .map(|&(mesh, world_from_counts, bits)| Placed {
            top: &tops[mesh],
            world_from_counts,
            bits,
        })
        .collect();
    let mut built = Scene::default();
    scene(placed.len(), |index| placed[index], most_parts, &mut built);
    built
}

/// A point of the world in `scene`'s counts, as a shader's floats find it.
fn in_counts(scene: &Scene, world: Vec3) -> Vec3 {
    let p = world - Vec3::from_array(scene.center);
    let rows = scene.rows.map(Vec3::from_array);
    Vec3::new(rows[0].dot(p), rows[1].dot(p), rows[2].dot(p)) + 32767.5
}

#[test]
fn a_scenes_parts_hold_each_instances_triangles_once_within_its_boxes() {
    let (sources, instances) = placed();
    let meshes: Vec<Mesh> = (sources.iter())
        .map(|(positions, indices)| triangles(positions, indices))
        .collect();
    for most_parts in [0, 5, 6, 23, 1000] {
        let built = scene_of(&meshes, &instances, most_parts);
        let parts = built.parts.len();
        assert!(parts >= instances.len() && parts <= most_parts.max(instances.len()));
        if most_parts == 1000 {
            assert!(parts > instances.len() * 4, "opened");
        }
        let mut found: Vec<Vec<u32>> = (instances.iter())
            .map(|&(mesh, ..)| vec![0; meshes[mesh].triangles.len()])
            .collect();
        // Each 4-wide node with the box around it and its depth, from the root down.
        let whole = ([0; 3], [u16::MAX; 3]);
        let mut nodes = vec![(0usize, whole, 0u32)];
        let mut leaves = 0;
        let mut deepest = 0;
        while let Some((node, around, depth)) = nodes.pop() {
            let packed_node = &built.nodes[node];
            let mut non_empty = 0;
            for slot in 0..4 {
                let (least, most, link) = unpacked_slot(packed_node, slot);
                if link == EMPTY {
                    assert_eq!(least, [0; 3]);
                    assert_eq!(most, [0; 3]);
                    continue;
                }
                non_empty += 1;
                for axis in 0..3 {
                    assert!(around.0[axis] <= least[axis] && most[axis] <= around.1[axis]);
                }
                if link & LEAF == 0 {
                    nodes.push((link as usize, (least, most), depth + 1));
                    continue;
                }
                deepest = deepest.max(depth + 1);
                leaves += 1;
                let [first, subtree] = built.parts[(link & !LEAF) as usize];
                let instance = (first & 0x3FFF_FFFF) as usize;
                let (mesh, world_from_counts, bits) = instances[instance];
                assert_eq!(first >> 30, bits);
                // Every corner under the part is in the leaf's box, as a shader places it.
                let mut under = vec![0; meshes[mesh].triangles.len()];
                gathered(&meshes[mesh], subtree, &mut under);
                let (positions, indices) = &sources[mesh];
                for (triangle, _) in under.iter().enumerate().filter(|&(_, &times)| times > 0) {
                    found[instance][triangle] += 1;
                    for corner in 0..3 {
                        let at = positions[indices[triangle * 3 + corner] as usize];
                        let at = DVec3::new(at[0].into(), at[1].into(), at[2].into());
                        let counts =
                            in_counts(&built, world_from_counts.transform_point3(at).as_vec3());
                        for axis in 0..3 {
                            assert!(
                                f32::from(least[axis]) + 0.5 <= counts[axis]
                                    && counts[axis] <= f32::from(most[axis]) - 0.5,
                                "instance {instance}'s triangle {triangle} leaves its part's box"
                            );
                        }
                    }
                }
            }
            assert!(non_empty >= 1);
        }
        assert!(deepest <= SCENE_DEPTH);
        assert_eq!(leaves, parts);
        assert!(found.iter().flatten().all(|&times| times == 1));
    }
    // Reusing an already-populated Scene produces bit-identical output.
    let tops: Vec<Top> = meshes.iter().map(|mesh| mesh.top(16)).collect();
    let placed_list: Vec<Placed<'_>> = (instances.iter())
        .map(|&(mesh, world_from_counts, bits)| Placed {
            top: &tops[mesh],
            world_from_counts,
            bits,
        })
        .collect();
    let mut reused = Scene::default();
    scene(placed_list.len(), |i| placed_list[i], 60, &mut reused);
    let first = reused.clone();
    scene(placed_list.len(), |i| placed_list[i], 60, &mut reused);
    assert_eq!(reused, first);
}

#[test]
fn a_scene_turns_to_its_instances_axes_where_boxes_get_smaller() {
    let (positions, indices) = scattered(300);
    let meshes = [triangles(&positions, &indices)];
    let turned = |turn: f64, to: f64| {
        let turn = DQuat::from_rotation_y(turn);
        DMat4::from_scale_rotation_translation(DVec3::splat(1.0e-3), turn, DVec3::splat(to))
    };
    // Along the world's axes, the scene's counts are the world's, scaled.
    let straight = scene_of(
        &meshes,
        &[(0, turned(0.0, 0.0), 0), (0, turned(0.0, 90.0), 0)],
        2,
    );
    let [x, y, z] = straight.rows;
    assert!(x[0] > 0.0 && x[0] == y[1] && x[0] == z[2]);
    assert_eq!([x[1], x[2], y[0], y[2], z[0], z[1]], [0.0; 6]);
    // Turned alike, they're the instances' own, where the instances' boxes are smallest.
    let both = scene_of(
        &meshes,
        &[(0, turned(0.5, 0.0), 0), (0, turned(0.5, 90.0), 0)],
        2,
    );
    let [x, _, z] = both.rows;
    let scale = Vec3::from_array(x).length();
    assert!((x[0] / scale - libm::cosf(0.5)).abs() < 1.0e-6, "{x:?}");
    assert!((x[2] / scale + libm::sinf(0.5)).abs() < 1.0e-6, "{x:?}");
    assert!((z[0] / scale - libm::sinf(0.5)).abs() < 1.0e-6, "{z:?}");
    // A quarter turn's boxes are no smaller than the world's own, so the world's axes stay.
    let quarter = std::f64::consts::FRAC_PI_2;
    let square = scene_of(&meshes, &[(0, turned(quarter, 0.0), 0)], 1);
    assert_eq!(square.rows[0][2], 0.0);
}

#[test]
fn no_instances_make_no_node() {
    let mut built = Scene {
        nodes: vec![[1; 16]],
        parts: vec![[1; 2]],
        center: [1.0; 3],
        rows: [[1.0; 3]; 3],
        ..Scene::default()
    };
    scene(0, |_| unreachable!("no instance"), 100, &mut built);
    assert!(built.nodes.is_empty() && built.parts.is_empty());
}

/// What a walk finds: how far along the ray, and the instance and its triangle.
type Found = Option<(f32, u32, u32)>;

/// What a walk records besides its hit: peak stack occupancy and how many stacked entries were
/// culled at pop time.
struct WalkStats {
    found: Found,
    max_stack: usize,
    culled: usize,
}

/// A ray in a hierarchy's counts: from `o`, t counted from `start`, by `inverse` of its direction.
#[derive(Clone, Copy)]
struct Ray {
    o: Vec3,
    inverse: Vec3,
    start: f32,
}

impl Ray {
    /// As `started` in gg-renderer's `shaders/trace.slang` counts t.
    fn new(o: Vec3, d: Vec3) -> Self {
        let off = (o - 32767.5).abs().max_element();
        let start = if off <= 65536.0 {
            0.0
        } else {
            (Vec3::splat(32767.5) - o).dot(d) / d.dot(d)
        };
        let tiny = d.abs().cmplt(Vec3::splat(1.0e-20));
        Self {
            o: o + d * start,
            inverse: 1.0 / Vec3::select(tiny, Vec3::splat(1.0e-20), d),
            start,
        }
    }

    /// Tests all four SOA child slots of `node` against `self` before `reach`.
    ///
    /// Returns ascending integer keys `(t_enter_quant_bits | slot)` for hits and `u32::MAX` for
    /// misses or [`EMPTY`] slots, sorted by a 5-comparator network.
    fn crosses4(&self, node: &[u32; 16], reach: f32) -> [u32; 4] {
        let min_x = [0, 1, 2, 3].map(|i| (node[i] & 0xFFFF) as f32);
        let max_x = [0, 1, 2, 3].map(|i| (node[i] >> 16) as f32);
        let min_y = [0, 1, 2, 3].map(|i| (node[4 + i] & 0xFFFF) as f32);
        let max_y = [0, 1, 2, 3].map(|i| (node[4 + i] >> 16) as f32);
        let min_z = [0, 1, 2, 3].map(|i| (node[8 + i] & 0xFFFF) as f32);
        let max_z = [0, 1, 2, 3].map(|i| (node[8 + i] >> 16) as f32);

        let mut keys = [u32::MAX; 4];
        let max_t = reach - self.start;
        for i in 0..4 {
            if node[12 + i] == EMPTY {
                continue;
            }
            let ax = (min_x[i] - self.o.x) * self.inverse.x;
            let bx = (max_x[i] - self.o.x) * self.inverse.x;
            let ay = (min_y[i] - self.o.y) * self.inverse.y;
            let by = (max_y[i] - self.o.y) * self.inverse.y;
            let az = (min_z[i] - self.o.z) * self.inverse.z;
            let bz = (max_z[i] - self.o.z) * self.inverse.z;
            let entered = ax.min(bx).max(ay.min(by)).max(az.min(bz)).max(-self.start);
            let left = ax.max(bx).min(ay.max(by)).min(az.max(bz));
            let left = left + left.abs() * 4.0e-7;
            if entered <= left.min(max_t) {
                // Adding +0.0 clears negative zero so bit 31 is always 0.
                let t_enter = (entered + self.start).max(0.0) + 0.0;
                keys[i] = (t_enter.to_bits() & !3u32) | (i as u32);
            }
        }

        // 5-comparator sorting network: nearest hit at keys[0], misses (u32::MAX) at end.
        let mut swap = |a: usize, b: usize| {
            let lo = keys[a].min(keys[b]);
            let hi = keys[a].max(keys[b]);
            keys[a] = lo;
            keys[b] = hi;
        };
        swap(0, 2);
        swap(1, 3);
        swap(0, 1);
        swap(2, 3);
        swap(1, 2);
        keys
    }
}

/// Precomputed permuted shear basis for watertight ray/triangle intersection (Woop et al., 2013).
#[derive(Clone, Copy)]
struct ShearBasis {
    basis_x: Vec3,
    basis_y: Vec3,
    basis_z: Vec3,
}

impl ShearBasis {
    fn new(d: Vec3) -> Self {
        let size = d.abs();
        let kz = if size.x > size.y {
            if size.x > size.z { 0 } else { 2 }
        } else if size.y > size.z {
            1
        } else {
            2
        };
        let mut kx = if kz == 2 { 0 } else { kz + 1 };
        let mut ky = if kx == 2 { 0 } else { kx + 1 };
        if d[kz] < 0.0 {
            std::mem::swap(&mut kx, &mut ky);
        }
        let inv_dz = 1.0 / d[kz];
        let mut bx = [0.0; 3];
        let mut by = [0.0; 3];
        let mut bz = [0.0; 3];
        bx[kx] = 1.0;
        bx[kz] = -d[kx] * inv_dz;
        by[ky] = 1.0;
        by[kz] = -d[ky] * inv_dz;
        bz[kz] = inv_dz;
        Self {
            basis_x: Vec3::from_array(bx),
            basis_y: Vec3::from_array(by),
            basis_z: Vec3::from_array(bz),
        }
    }
}

/// Active mesh state while a walk is inside an instance's subtree.
#[derive(Clone, Copy)]
struct MeshWalk {
    instance: u32,
    floor: usize,
    ray: Ray,
    shear: ShearBasis,
    both: bool,
}

/// Walks `scene` as `Walked::walk` in gg-renderer's `shaders/trace.slang` does: the nearest
/// triangle the ray from `origin` along `direction` finds, front faces only except for an instance
/// whose bits' first is set.
fn walk_with_stats(
    scene: &Scene,
    meshes: &[&Mesh],
    of: &[usize],
    rows: &[[Vec3; 4]],
    origin: Vec3,
    direction: Vec3,
) -> WalkStats {
    let mut found: Found = None;
    let mut reach = f32::MAX;
    if scene.nodes.is_empty() {
        return WalkStats {
            found: None,
            max_stack: 0,
            culled: 0,
        };
    }
    let scene_rows = scene.rows.map(Vec3::from_array);
    let turned = |v: Vec3| {
        Vec3::new(
            scene_rows[0].dot(v),
            scene_rows[1].dot(v),
            scene_rows[2].dot(v),
        )
    };
    let scene_ray = Ray::new(
        turned(origin - Vec3::from_array(scene.center)) + 32767.5,
        turned(direction),
    );
    let mut stack = [(0u32, 0.0f32); MOST_LINKS];
    let mut kept = 0usize;
    let mut max_stack = 0usize;
    let mut culled = 0usize;
    let mut link = 0u32;
    let mut within: Option<MeshWalk> = None;
    loop {
        let ray = within.map_or(scene_ray, |mesh_walk| mesh_walk.ray);
        if link & LEAF == 0 {
            let nodes = match within {
                Some(mesh_walk) => &meshes[of[mesh_walk.instance as usize]].nodes,
                None => &scene.nodes,
            };
            let node = &nodes[link as usize];
            let keys = ray.crosses4(node, reach);
            if keys[0] != u32::MAX {
                for &key in keys[1..4].iter().rev() {
                    if key != u32::MAX {
                        let slot = (key & 3) as usize;
                        let t_enter = f32::from_bits(key & !3u32);
                        assert!(kept < MOST_LINKS, "stack exceeded MOST_LINKS");
                        stack[kept] = (node[12 + slot], t_enter);
                        kept += 1;
                        max_stack = max_stack.max(kept);
                    }
                }
                link = node[12 + (keys[0] & 3) as usize];
                continue;
            }
        } else if let Some(mesh_walk) = within {
            let mesh = meshes[of[mesh_walk.instance as usize]];
            let first = (link & FIRST) as usize;
            let shear = mesh_walk.shear;
            for met in &mesh.triangles[first..=first + ((link >> 28) & 7) as usize] {
                let low = |word: u32| (word & 0xFFFF) as f32;
                let high = |word: u32| (word >> 16) as f32;
                let a = Vec3::new(low(met[0]), high(met[0]), low(met[1])) - mesh_walk.ray.o;
                let b = Vec3::new(high(met[1]), low(met[2]), high(met[2])) - mesh_walk.ray.o;
                let c = Vec3::new(low(met[3]), high(met[3]), low(met[4])) - mesh_walk.ray.o;
                let sa = (shear.basis_x.dot(a), shear.basis_y.dot(a));
                let sb = (shear.basis_x.dot(b), shear.basis_y.dot(b));
                let sc = (shear.basis_x.dot(c), shear.basis_y.dot(c));
                let u = sc.0 * sb.1 - sc.1 * sb.0;
                let v = sa.0 * sc.1 - sa.1 * sc.0;
                let w = sb.0 * sa.1 - sb.1 * sa.0;
                if (u < 0.0 || v < 0.0 || w < 0.0) && (u > 0.0 || v > 0.0 || w > 0.0) {
                    continue;
                }
                let sum = u + v + w;
                if sum == 0.0 || (sum < 0.0 && !mesh_walk.both) {
                    continue;
                }
                let az = shear.basis_z.dot(a);
                let bz = shear.basis_z.dot(b);
                let cz = shear.basis_z.dot(c);
                let t = (u * az + v * bz + w * cz) / sum + mesh_walk.ray.start;
                if t > 0.0 && t < reach {
                    reach = t;
                    found = Some((t, mesh_walk.instance, met[5]));
                }
            }
        } else {
            let [first, subtree] = scene.parts[(link & !LEAF) as usize];
            let instance = first & 0x3FFF_FFFF;
            let both = first & 0x4000_0000 != 0;
            let [x, y, z, w] = rows[instance as usize];
            let placed = |v: Vec3| Vec3::new(x.dot(v), y.dot(v), z.dot(v));
            let d = placed(direction);
            within = Some(MeshWalk {
                instance,
                floor: kept,
                ray: Ray::new(placed(origin) + w, d),
                shear: ShearBasis::new(d),
                both,
            });
            link = subtree;
            continue;
        }
        let mut popped = None;
        loop {
            if within.is_some_and(|mesh_walk| kept == mesh_walk.floor) {
                within = None;
            }
            if kept == 0 {
                break;
            }
            kept -= 1;
            let (next_link, t_enter) = stack[kept];
            if t_enter <= reach {
                popped = Some(next_link);
                break;
            }
            culled += 1;
        }
        let Some(next) = popped else {
            return WalkStats {
                found,
                max_stack,
                culled,
            };
        };
        link = next;
    }
}

fn walk(
    scene: &Scene,
    meshes: &[&Mesh],
    of: &[usize],
    rows: &[[Vec3; 4]],
    origin: Vec3,
    direction: Vec3,
) -> Found {
    walk_with_stats(scene, meshes, of, rows, origin, direction).found
}

/// Brute-force nearest triangle in doubles (Möller and Trumbore, 1997).
fn brute_force(
    corners: &[Vec<[DVec3; 3]>],
    instances: &[Instance],
    origin: Vec3,
    direction: Vec3,
) -> Option<(f64, u32, u32, f64)> {
    let (o, d) = (origin.as_dvec3(), direction.as_dvec3());
    let mut nearest: Option<(f64, u32, u32, f64)> = None;
    for (instance, triangles) in corners.iter().enumerate() {
        let both = instances[instance].2 & 1 != 0;
        for (triangle, [a, b, c]) in triangles.iter().enumerate() {
            let (ab, ac) = (*b - *a, *c - *a);
            let p = d.cross(ac);
            let det = ab.dot(p);
            let s = o - *a;
            let (u, q) = (s.dot(p) / det, s.cross(ab));
            let (v, t) = (d.dot(q) / det, ac.dot(q) / det);
            let inside = u >= 0.0 && v >= 0.0 && u + v <= 1.0 && t > 0.0;
            // From the front, the triangle's normal is against the ray.
            let front = ab.cross(ac).dot(d) < 0.0;
            if inside && (front || both) && nearest.is_none_or(|(least, ..)| t < least) {
                // How near an edge: a hit there may round to either side.
                let edge = u.min(v).min(1.0 - u - v);
                nearest = Some((t, instance as u32, triangle as u32, edge));
            }
        }
    }
    nearest
}

#[test]
fn a_walk_finds_the_nearest_triangle_of_all() {
    let (sources, instances) = placed();
    let meshes: Vec<Mesh> = (sources.iter())
        .map(|(positions, indices)| triangles(positions, indices))
        .collect();
    let meshes: Vec<&Mesh> = meshes.iter().collect();
    let of: Vec<usize> = instances.iter().map(|&(mesh, ..)| mesh).collect();
    // From the world to each instance's mesh's counts, as a shader's floats have it: three rows'
    // first three parts, then their fourth.
    let rows: Vec<[Vec3; 4]> = (instances.iter())
        .map(|(_, world_from_counts, _)| {
            let inverse = world_from_counts.inverse().as_mat4().transpose();
            let [x, y, z] = [inverse.x_axis, inverse.y_axis, inverse.z_axis];
            [
                x.truncate(),
                y.truncate(),
                z.truncate(),
                Vec3::new(x.w, y.w, z.w),
            ]
        })
        .collect();
    // Each instance's triangles' corners in the world, in doubles.
    let corners: Vec<Vec<[DVec3; 3]>> = (instances.iter())
        .map(|&(mesh, world_from_counts, _)| {
            let (positions, indices) = &sources[mesh];
            let (triangles, _) = indices.as_chunks::<3>();
            (triangles.iter())
                .map(|triangle| {
                    triangle.map(|corner| {
                        let at = positions[corner as usize];
                        let at = DVec3::new(at[0].into(), at[1].into(), at[2].into());
                        world_from_counts.transform_point3(at)
                    })
                })
                .collect()
        })
        .collect();
    let mut random = Random(23);
    for most_parts in [0, 9, 60] {
        let scene = scene_of(
            &[meshes[0].clone(), meshes[1].clone()],
            &instances,
            most_parts,
        );
        let mut hits = 0;
        let mut culled_total = 0;
        for ray_idx in 0..450 {
            // At a point well inside a triangle, from a point of the scene (or far outside on the
            // last 50 rays to exercise `scene_ray.start != 0.0`): no ray's hit is at an edge.
            let instance = (random.next() * instances.len() as f32) as usize;
            let triangle = (random.next() * corners[instance].len() as f32) as usize;
            let [a, b, c] = corners[instance][triangle];
            let (u, v) = (
                0.2 + 0.3 * f64::from(random.next()),
                0.2 + 0.3 * f64::from(random.next()),
            );
            let target = a + (b - a) * u + (c - a) * v;
            let span = if ray_idx < 400 { 120.0 } else { 2000.0 };
            let offset = if ray_idx < 400 { 40.0 } else { 1000.0 };
            let origin = DVec3::new(
                f64::from(random.next()) * span - offset,
                f64::from(random.next()) * span - offset,
                f64::from(random.next()) * span - offset,
            );
            let origin = origin.as_vec3();
            let direction = (target.as_vec3() - origin).normalize();
            let (o, d) = (origin.as_dvec3(), direction.as_dvec3());
            let nearest = brute_force(&corners, &instances, origin, direction);
            let stats = walk_with_stats(&scene, &meshes, &of, &rows, origin, direction);
            culled_total += stats.culled;
            match (nearest, stats.found) {
                (None, None) => {}
                (Some((t, instance, triangle, _)), Some((found, at, which))) => {
                    hits += 1;
                    assert_eq!((at, which), (instance, triangle), "{most_parts} parts");
                    // Where the walk found it is on the triangle's plane, within a few counts:
                    // along a ray that grazes the plane, that's far more of t.
                    let [a, b, c] = corners[instance as usize][triangle as usize];
                    let off = (o + d * f64::from(found) - a).dot((b - a).cross(c - a).normalize());
                    assert!(
                        off.abs() < 5.0e-3,
                        "{found} against {t}, {off} off the plane"
                    );
                }
                // A back face or a miss past an edge, by a hair.
                (Some((.., edge)), None) => assert!(edge < 1.0e-4, "missed {nearest:?}"),
                (None, Some(found)) => panic!("found {found:?}, where no triangle is"),
            }
        }
        assert!(hits > 200, "{hits} hits of 450 rays");
        assert!(culled_total > 0, "pop-time culling active");
    }
}

#[test]
fn empty_slot_at_origin_is_never_visited() {
    // 1) Single-triangle mesh: 3 EMPTY slots in scene.nodes[0] with zero bounds at (0, 0, 0).
    let single_positions = [
        [50000, 10000, 20000],
        [51000, 10000, 20000],
        [50000, 11000, 20000],
    ];
    let single_mesh = triangles(&single_positions, &[0, 1, 2]);
    assert_eq!(&single_mesh.nodes[0][13..16], &[EMPTY; 3]);
    assert_eq!(single_mesh.nodes[0][1], 0);
    assert_eq!(single_mesh.nodes[0][5], 0);
    assert_eq!(single_mesh.nodes[0][9], 0);

    // 2) Two widely separated triangles whose union box includes (0, 0, 0), while neither
    // triangle touches (0, 0, 0). They split into 2 leaves, so a ray through (0, 0, 0) enters
    // `mesh.nodes[0]` and directly tests its 2 EMPTY slots (which have zero bounds at (0, 0, 0)).
    let pair_positions = [
        [0, 10000, 20000],
        [1000, 10000, 20000],
        [0, 11000, 20000],
        [10000, 0, 0],
        [11000, 0, 0],
        [10000, 1000, 0],
    ];
    let pair_mesh = triangles(&pair_positions, &[0, 1, 2, 3, 4, 5]);
    assert_eq!(&pair_mesh.nodes[0][14..16], &[EMPTY; 2]);
    assert_eq!(pair_mesh.nodes[0][2], 0);
    assert_eq!(pair_mesh.nodes[0][6], 0);
    assert_eq!(pair_mesh.nodes[0][10], 0);

    let world_from_counts = DMat4::IDENTITY;
    let inverse = world_from_counts.inverse().as_mat4().transpose();
    let [x, y, z] = [inverse.x_axis, inverse.y_axis, inverse.z_axis];
    let rows = [[
        x.truncate(),
        y.truncate(),
        z.truncate(),
        Vec3::new(x.w, y.w, z.w),
    ]];

    for (mesh, hit_origin) in [
        (&single_mesh, Vec3::new(50250.0, 10250.0, 19000.0)),
        (&pair_mesh, Vec3::new(250.0, 10250.0, 19000.0)),
    ] {
        // Keep `most_parts = 1` so `pair_mesh` enters `mesh.nodes[0]` directly.
        let built = scene_of(
            std::slice::from_ref(mesh),
            &[(0usize, world_from_counts, 1u32)],
            1,
        );
        assert_eq!(&built.nodes[0][13..16], &[EMPTY; 3]);
        let meshes = [mesh];
        let of = [0usize];

        // Rays through mesh (0, 0, 0) and through scene count (0, 0, 0) miss cleanly without
        // touching any EMPTY slot.
        let scene_origin_world =
            Vec3::from_array(built.center) - Vec3::splat(32767.5 / built.rows[0][0]);
        for (origin, direction) in [
            (Vec3::new(-10.0, -10.0, -10.0), Vec3::ONE.normalize()),
            (Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0)),
            (scene_origin_world + Vec3::ONE, -Vec3::ONE.normalize()),
            (scene_origin_world, Vec3::new(0.0, 1.0, 0.0)),
        ] {
            assert_eq!(
                walk(&built, &meshes, &of, &rows, origin, direction),
                None,
                "ray ({origin:?}, {direction:?}) hit an empty slot"
            );
        }

        // A ray aimed at the actual triangle hits it cleanly.
        let hit = walk(
            &built,
            &meshes,
            &of,
            &rows,
            hit_origin,
            Vec3::new(0.0, 0.0, 1.0),
        );
        let (t, instance, triangle) = hit.expect("should hit the triangle");
        assert_eq!((instance, triangle), (0, 0));
        assert!((t - 1000.0).abs() < 1.0e-2);
    }
}

#[test]
fn walk_stack_never_exceeds_most_links() {
    assert_eq!(MOST_LINKS, 84);
    // Construct a worst-case spine of exact depth SCENE_DEPTH (12) entering a mesh spine of exact
    // depth MESH_DEPTH (16). At every level, slot 0 is the nearest child (continuing down the
    // spine) while slots 1..3 are slightly farther overlapping boxes, forcing 3 pushes per level
    // and reaching the exact theoretical peak of 3 * (12 + 16) = 84 without exceeding it.
    let make_spine = |depth: u32, leaf_link: u32| -> Vec<[u32; 16]> {
        let mut nodes = Vec::with_capacity(depth as usize);
        for level in 0..depth {
            let mut node = [0u32; 16];
            for slot in 0..4u32 {
                // Slot 0 starts at x = 10, slots 1..3 start at x = 20, 30, 40 so slot 0 is
                // visited first while all 3 siblings are pushed.
                let min_x = 10 + slot * 10;
                let max_x = 65500u32;
                node[slot as usize] = min_x | (max_x << 16);
                node[4 + slot as usize] = 10 | (65500 << 16);
                node[8 + slot as usize] = 10 | (65500 << 16);
                node[12 + slot as usize] = if slot == 0 && level + 1 < depth {
                    level + 1
                } else {
                    leaf_link
                };
            }
            nodes.push(node);
        }
        nodes
    };

    // Triangle lies outside the ray so `reach` stays `f32::MAX` and nothing is culled at pop time.
    let far_triangle = [
        60000 | (60000 << 16),
        60000 | (60100 << 16),
        60000 | (60000 << 16),
        60000 | (60100 << 16),
        60000,
        0,
    ];
    let mesh = Mesh {
        nodes: make_spine(MESH_DEPTH, LEAF),
        triangles: vec![far_triangle],
    };
    let synthetic_scene = Scene {
        nodes: make_spine(SCENE_DEPTH, LEAF),
        parts: vec![[0, 0]],
        center: [0.0; 3],
        rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        scratch: Scratch::default(),
    };
    let rows = [[Vec3::X, Vec3::Y, Vec3::Z, Vec3::splat(32767.5)]];
    let stats = walk_with_stats(
        &synthetic_scene,
        &[&mesh],
        &[0],
        &rows,
        Vec3::new(-32767.5, -32700.0, -32700.0),
        Vec3::X,
    );
    assert_eq!(stats.found, None);
    assert_eq!(stats.max_stack, MOST_LINKS);
}
