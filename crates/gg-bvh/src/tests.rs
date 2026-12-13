use gg_core::math::{DQuat, Vec3, libm};

use super::*;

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

/// Walks `mesh` from `node`, at `depth`, whose parent's box is `around`.
///
/// Checks that each box is within its parent's and each triangle within its leaf's. Counts each
/// triangle found in `found`, and returns the deepest node's depth.
fn walked(
    mesh: &Mesh,
    positions: &[[u16; 3]],
    indices: &[u32],
    node: usize,
    depth: u32,
    around: ([u16; 3], [u16; 3]),
    found: &mut [u32],
) -> u32 {
    let (least, most, link) = unpacked(mesh.nodes[node]);
    for axis in 0..3 {
        assert!(
            around.0[axis] <= least[axis] && most[axis] <= around.1[axis],
            "node {node}'s box leaves its parent's"
        );
    }
    if link & LEAF == 0 {
        let child = link as usize;
        let first = walked(
            mesh,
            positions,
            indices,
            child,
            depth + 1,
            (least, most),
            found,
        );
        let second = walked(
            mesh,
            positions,
            indices,
            child + 1,
            depth + 1,
            (least, most),
            found,
        );
        return first.max(second);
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
    depth
}

#[test]
fn a_mesh_holds_each_triangle_once_within_its_boxes() {
    for count in [1, 2, 5, 1000] {
        let (positions, indices) = scattered(count);
        let mesh = triangles(&positions, &indices);
        let mut found = vec![0; count];
        let whole = ([0; 3], [u16::MAX; 3]);
        let depth = walked(&mesh, &positions, &indices, 0, 0, whole, &mut found);
        assert!(depth <= MESH_DEPTH);
        assert!(found.iter().all(|&times| times == 1), "{count} triangles");
    }
}

#[test]
fn triangles_at_one_place_split_at_the_median() {
    // Every center is the same, so no bin splits them.
    let positions = [[5, 5, 5], [9, 5, 5], [5, 9, 5]];
    let indices: Vec<u32> = (0..64).flat_map(|_| [0, 1, 2]).collect();
    let mesh = triangles(&positions, &indices);
    let mut found = vec![0; 64];
    let whole = ([0; 3], [u16::MAX; 3]);
    let depth = walked(&mesh, &positions, &indices, 0, 0, whole, &mut found);
    assert_eq!(depth, 4, "64 triangles halve into leaves of 4");
    assert!(found.iter().all(|&times| times == 1));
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
    let mut items = boxes(64);
    let (deepest, held) = measured(&build(&mut items, 1, 64), 0, 0);
    assert!(deepest > 12, "unbounded, it's {deepest} deep");
    assert_eq!(held, 64);
    for depth in [6, 7, 10] {
        let mut items = boxes(64);
        let (deepest, held) = measured(&build(&mut items, 1, depth), 0, 0);
        assert!(deepest <= depth, "{deepest} deep, past {depth}");
        assert_eq!(held, 64);
        let mut order: Vec<u32> = items.iter().map(|item| item.index).collect();
        order.sort_unstable();
        assert!(order.iter().copied().eq(0..64));
    }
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
    build(&mut items, 1, 3);
}

/// Counts in `found` each triangle under `link` of `mesh`.
fn gathered(mesh: &Mesh, link: u32, found: &mut [u32]) {
    if link & LEAF == 0 {
        for child in [link, link + 1] {
            gathered(mesh, mesh.nodes[child as usize][3], found);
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
        let ends: Vec<&TopNode> = (top.nodes.iter())
            .filter(|node| node.children == 0)
            .collect();
        assert!(ends.len() <= parts, "{} parts of {parts}", ends.len());
        assert_eq!(top.nodes.len(), ends.len() * 2 - 1);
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
    scene(&placed, most_parts, &mut built);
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
        assert_eq!(built.nodes.len(), parts * 2 - 1, "a part to a leaf");
        if most_parts == 1000 {
            assert!(parts > instances.len() * 4, "opened");
        }
        let mut found: Vec<Vec<u32>> = (instances.iter())
            .map(|&(mesh, ..)| vec![0; meshes[mesh].triangles.len()])
            .collect();
        // Each node with the box around it, from the root down.
        let whole = ([0; 3], [u16::MAX; 3]);
        let mut nodes = vec![(0, whole)];
        let mut leaves = 0;
        while let Some((node, around)) = nodes.pop() {
            let (least, most, link) = unpacked(built.nodes[node]);
            for axis in 0..3 {
                assert!(around.0[axis] <= least[axis] && most[axis] <= around.1[axis]);
            }
            if link & LEAF == 0 {
                nodes.extend([
                    (link as usize, (least, most)),
                    (link as usize + 1, (least, most)),
                ]);
                continue;
            }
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
        assert_eq!(leaves, parts);
        assert!(found.iter().flatten().all(|&times| times == 1));
    }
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
        nodes: vec![[1; 4]],
        parts: vec![[1; 2]],
        center: [1.0; 3],
        rows: [[1.0; 3]; 3],
    };
    scene(&[], 100, &mut built);
    assert!(built.nodes.is_empty() && built.parts.is_empty());
}

/// What a walk finds: how far along the ray, and the instance and its triangle.
type Found = Option<(f32, u32, u32)>;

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

    /// Whether it crosses `node`'s box before `reach`, and where it enters it.
    fn crosses(&self, node: [u32; 4], reach: f32) -> Option<f32> {
        let (least, most, _) = unpacked(node);
        let a = (Vec3::from_array(least.map(f32::from)) - self.o) * self.inverse;
        let b = (Vec3::from_array(most.map(f32::from)) - self.o) * self.inverse;
        let entered = a.min(b).max_element().max(-self.start);
        let left = a.max(b).min_element();
        let left = left + left.abs() * 4.0e-7;
        (entered <= left.min(reach - self.start)).then_some(entered)
    }
}

/// Walks `scene` as `Walked::walk` in gg-renderer's `shaders/trace.slang` does: the nearest
/// triangle the ray from `origin` along `direction` finds, front faces only but for an instance
/// whose bits' first is set.
fn walk(
    scene: &Scene,
    meshes: &[&Mesh],
    of: &[usize],
    rows: &[[Vec3; 4]],
    origin: Vec3,
    direction: Vec3,
) -> Found {
    let mut found: Found = None;
    let mut reach = f32::MAX;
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
    if scene.nodes.is_empty() || scene_ray.crosses(scene.nodes[0], reach).is_none() {
        return None;
    }
    let mut links: Vec<u32> = Vec::new();
    let mut link = scene.nodes[0][3];
    // The mesh the walk is in: its instance, the links its part's walk began over, its ray and
    // the ray's direction there.
    let mut within: Option<(u32, usize, Ray, Vec3)> = None;
    loop {
        let ray = within.map_or(scene_ray, |(.., ray, _)| ray);
        if link & LEAF == 0 {
            let nodes = match within {
                Some((instance, ..)) => &meshes[of[instance as usize]].nodes,
                None => &scene.nodes,
            };
            let [one, other] = [nodes[link as usize], nodes[link as usize + 1]];
            match (ray.crosses(one, reach), ray.crosses(other, reach)) {
                (Some(first), Some(second)) => {
                    let [near, far] = if first <= second {
                        [one, other]
                    } else {
                        [other, one]
                    };
                    links.push(far[3]);
                    link = near[3];
                    continue;
                }
                (Some(_), None) => {
                    link = one[3];
                    continue;
                }
                (None, Some(_)) => {
                    link = other[3];
                    continue;
                }
                (None, None) => {}
            }
        } else if let Some((instance, _, ray, d)) = within {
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
            let shear = Vec3::new(d[kx], d[ky], 1.0) / d[kz];
            let both = scene
                .parts
                .iter()
                .any(|part| part[0] & 0x3FFF_FFFF == instance && part[0] & 0x4000_0000 != 0);
            let mesh = meshes[of[instance as usize]];
            let first = (link & FIRST) as usize;
            for met in &mesh.triangles[first..=first + ((link >> 28) & 7) as usize] {
                let low = |word: u32| (word & 0xFFFF) as f32;
                let high = |word: u32| (word >> 16) as f32;
                let a = Vec3::new(low(met[0]), high(met[0]), low(met[1])) - ray.o;
                let b = Vec3::new(high(met[1]), low(met[2]), high(met[2])) - ray.o;
                let c = Vec3::new(low(met[3]), high(met[3]), low(met[4])) - ray.o;
                let sheared = |p: Vec3| (p[kx] - shear.x * p[kz], p[ky] - shear.y * p[kz]);
                let (sa, sb, sc) = (sheared(a), sheared(b), sheared(c));
                let u = sc.0 * sb.1 - sc.1 * sb.0;
                let v = sa.0 * sc.1 - sa.1 * sc.0;
                let w = sb.0 * sa.1 - sb.1 * sa.0;
                if (u < 0.0 || v < 0.0 || w < 0.0) && (u > 0.0 || v > 0.0 || w > 0.0) {
                    continue;
                }
                let sum = u + v + w;
                if sum == 0.0 || (sum < 0.0 && !both) {
                    continue;
                }
                let t = (u * a[kz] + v * b[kz] + w * c[kz]) * shear.z / sum + ray.start;
                if t > 0.0 && t < reach {
                    reach = t;
                    found = Some((t, instance, met[5]));
                }
            }
        } else {
            let [first, subtree] = scene.parts[(link & !LEAF) as usize];
            let instance = first & 0x3FFF_FFFF;
            let [x, y, z, w] = rows[instance as usize];
            let placed = |v: Vec3| Vec3::new(x.dot(v), y.dot(v), z.dot(v));
            let d = placed(direction);
            within = Some((instance, links.len(), Ray::new(placed(origin) + w, d), d));
            link = subtree;
            continue;
        }
        if within.is_some_and(|(_, floor, ..)| links.len() == floor) {
            within = None;
        }
        let Some(next) = links.pop() else {
            return found;
        };
        link = next;
    }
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
        for _ in 0..400 {
            // At a point well inside a triangle, from a point of the scene: no ray's hit is at
            // an edge, where rounding may find either side.
            let instance = (random.next() * instances.len() as f32) as usize;
            let triangle = (random.next() * corners[instance].len() as f32) as usize;
            let [a, b, c] = corners[instance][triangle];
            let (u, v) = (
                0.2 + 0.3 * f64::from(random.next()),
                0.2 + 0.3 * f64::from(random.next()),
            );
            let target = a + (b - a) * u + (c - a) * v;
            let origin = DVec3::new(
                f64::from(random.next()) * 120.0 - 40.0,
                f64::from(random.next()) * 120.0 - 40.0,
                f64::from(random.next()) * 120.0 - 40.0,
            );
            let origin = origin.as_vec3();
            let direction = (target.as_vec3() - origin).normalize();
            // The nearest of every triangle, in doubles (Möller and Trumbore, 1997).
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
            let walked = walk(&scene, &meshes, &of, &rows, origin, direction);
            match (nearest, walked) {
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
        assert!(hits > 200, "{hits} hits of 400 rays");
    }
}
