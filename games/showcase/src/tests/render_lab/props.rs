//! What several of the render lab's views hold: rooms' floors, furniture, lamps and pots.

use gg_engine::math::{DVec3, dvec2, dvec3};

use super::glb::{Material, Model, srgb};
use super::leaves;
use super::mesh::{Mesh, path, rounded};
use super::texture::{chance, cloud, mix};

/// Floorboards along Z over X and Z from `from` to `to`, `width` wide, each of its own shade and
/// piece of a grain that repeats every 1.6 m.
pub(super) fn boards(from: [f64; 2], to: [f64; 2], width: f64) -> Mesh {
    let count = ((to[0] - from[0]) / width).round();
    let width = (to[0] - from[0]) / count;
    let mut boards = Mesh::default();
    for row in 0..count as i64 {
        let x = from[0] + width * (row as f64 + 0.5);
        let mut z = from[1] - 1.7 * chance(row, 0, 101);
        let mut piece = 0;
        while z < to[1] {
            let end = z + mix(1.3, 2.1, chance(row, piece + 1, 103));
            let (near, far) = (z.max(from[1]), end.min(to[1]));
            if far - near > 0.02 {
                let size = dvec3(width - 0.0015, 0.02, far - near - 0.0015);
                let shade = mix(0.72, 1.0, chance(row, piece, 107));
                let part = dvec2(chance(row, piece, 109), chance(row, piece, 113));
                let board = Mesh::paver(size, 0.0015).texels(1.6, part);
                boards.add(board.at(x, -0.02, (near + far) / 2.0).tinted(dvec3(
                    shade,
                    shade * 0.97,
                    shade * 0.92,
                )));
            }
            z = end;
            piece += 1;
        }
    }
    boards
}

/// Square slabs over X and Z from `from` to `to`, `side` across with joints of `gap` between.
pub(super) fn paving(from: [f64; 2], to: [f64; 2], side: f64, gap: f64, seed: u64) -> Mesh {
    let mut paving = Mesh::default();
    let count = [0, 1].map(|axis| ((to[axis] - from[axis]) / side).round());
    let step = [0, 1].map(|axis| (to[axis] - from[axis]) / count[axis]);
    for row in 0..count[1] as i64 {
        for column in 0..count[0] as i64 {
            let shade = mix(0.74, 1.0, chance(column, row, seed));
            let warm = mix(0.94, 1.0, chance(column, row, seed + 1));
            let part = dvec2(chance(column, row, seed + 2), chance(column, row, seed + 3));
            let lift = 0.003 * chance(column, row, seed + 4);
            let slab = Mesh::paver(dvec3(step[0] - gap, 0.05, step[1] - gap), 0.005);
            paving.add(
                slab.texels(1.5, part)
                    .at(
                        from[0] + step[0] * (column as f64 + 0.5),
                        lift - 0.05,
                        from[1] + step[1] * (row as f64 + 0.5),
                    )
                    .tinted(dvec3(shade, shade * warm, shade * warm * warm)),
            );
        }
    }
    paving
}

/// A box of `size` with softly broken edges, its foot at `at`.
pub(super) fn bar(size: [f64; 3], at: [f64; 3]) -> Mesh {
    let size = DVec3::from_array(size);
    let radius = (size.min_element() * 0.2).min(0.006);
    Mesh::block(size, radius, 1).at(at[0], at[1], at[2])
}

/// A wooden chair of 46 cm seat height, its feet about the origin, facing +Z: the wood, then the
/// seat's cushion.
pub(super) fn chair() -> [Mesh; 2] {
    let mut wood = Mesh::default();
    let round = |a: DVec3, b: DVec3, thick: [f64; 2]| {
        let along = [a, a.lerp(b, 0.33), a.lerp(b, 0.67), b];
        // The grain runs along it, as wood's does.
        Mesh::tube(&along, |at| mix(thick[0], thick[1], at as f64 / 3.0), 12).quarter()
    };
    for side in [-1.0, 1.0] {
        // The front legs splay a little, and the back ones go on up as the back's posts.
        wood.add(round(
            dvec3(0.205 * side, 0.012, 0.2),
            dvec3(0.185 * side, 0.44, 0.17),
            [0.013, 0.018],
        ));
        let post = [
            dvec3(0.2 * side, 0.012, -0.235),
            dvec3(0.185 * side, 0.24, -0.195),
            dvec3(0.182 * side, 0.45, -0.185),
            dvec3(0.185 * side, 0.68, -0.215),
            dvec3(0.19 * side, 0.88, -0.27),
        ];
        let post = path(&post, 6);
        let last = post.len() as f64 - 1.0;
        let post = Mesh::tube(
            &post,
            |at| 0.0125 + 0.0055 * (1.0 - (2.0 * at as f64 / last - 1.0).abs()),
            12,
        );
        wood.add(post.quarter());
        wood.add(round(
            dvec3(0.195 * side, 0.2, 0.187),
            dvec3(0.19 * side, 0.2, -0.2),
            [0.009, 0.009],
        ));
        wood.add(bar([0.022, 0.05, 0.35], [0.183 * side, 0.395, -0.008]));
    }
    wood.add(bar([0.35, 0.05, 0.022], [0.0, 0.395, 0.17]));
    wood.add(bar([0.35, 0.05, 0.022], [0.0, 0.395, -0.186]));
    // The back's two slats, bent round the sitter.
    for (y, tall) in [(0.62, 0.055), (0.79, 0.09)] {
        let half = 0.186;
        let lean = -0.205 - (y - 0.6) * 0.3;
        let shape = |face: f64| {
            Mesh::surface(12, 4, move |u, v| {
                let x = half * (2.0 * u - 1.0) * face;
                let bend = -0.03 * (1.0 - (x / half) * (x / half));
                let up = 2.0 * v - 1.0;
                let round = 0.008 * (1.0 - up * up * up * up).max(0.0).sqrt();
                dvec3(x, y + tall * v, lean + bend - 0.3 * tall * v + face * round)
            })
        };
        wood.add(Mesh::of([shape(1.0), shape(-1.0)]).texels(0.25, dvec2(0.0, 0.0)));
    }
    let cushion = Mesh::block(dvec3(0.4, 0.035, 0.38), 0.0165, 5);
    [
        wood.texels(0.9, dvec2(0.0, 0.0)),
        cushion.at(0.0, 0.443, 0.0),
    ]
}

/// How high the round table's top is.
pub(super) const TABLE: f64 = 0.74;

/// A round table on a turned column with three feet, its foot at the origin.
pub(super) fn round_table() -> Mesh {
    let (radius, height) = (0.46, TABLE);
    let top = rounded(
        &[
            [0.0, height - 0.028, 0.0],
            [radius - 0.012, height - 0.028, 0.004],
            [radius, height - 0.014, 0.008],
            [radius, height, 0.007],
            [0.0, height, 0.0],
        ],
        4,
    );
    // The top's grain runs straight across it.
    let mut table = Mesh::turned_from(&top, 64);
    for vertex in &mut table.vertices {
        vertex.uv = dvec2(vertex.at.x, vertex.at.z + 0.3 * vertex.at.y);
    }
    let column = rounded(
        &[
            [0.0, 0.1, 0.0],
            [0.045, 0.1, 0.004],
            [0.05, 0.16, 0.02],
            [0.028, 0.24, 0.05],
            [0.026, height - 0.16, 0.08],
            [0.055, height - 0.05, 0.03],
            [0.09, height - 0.028, 0.0],
        ],
        5,
    );
    table.add(Mesh::turned_from(&column, 28).quarter());
    for foot in 0..3 {
        let leg = path(
            &[
                dvec3(0.0, 0.16, 0.02),
                dvec3(0.0, 0.13, 0.12),
                dvec3(0.0, 0.06, radius * 0.55),
                dvec3(0.0, 0.02, radius * 0.78),
            ],
            5,
        );
        let count = leg.len() as f64;
        let leg = Mesh::tube(&leg, |at| mix(0.026, 0.017, at as f64 / count), 12);
        table.add(leg.quarter().turned(120.0 * f64::from(foot) + 20.0));
    }
    table.texels(0.9, dvec2(0.0, 0.0))
}

/// A flowerpot of `radius` at its rim, as tall as it's wide, and the earth in it.
pub(super) fn pot(radius: f64) -> [Mesh; 2] {
    let tall = radius * 1.75;
    let wall = radius * 0.09;
    let band = tall * 0.8;
    let line = rounded(
        &[
            [0.0, 0.0, 0.0],
            [radius * 0.64, 0.0, 0.006],
            [radius * 0.88, band, 0.002],
            [radius * 0.98, band + 0.004, 0.004],
            [radius, tall, 0.006],
            [radius - wall, tall, 0.006],
            [radius - wall * 1.4, tall * 0.8, 0.0],
        ],
        4,
    );
    let earth = Mesh::surface(28, 5, |u, v| {
        let turn = std::f64::consts::TAU * u;
        let reach = radius * 0.9 * (1.0 - v);
        let (sin, cos) = (
            gg_engine::math::libm::sin(turn),
            gg_engine::math::libm::cos(turn),
        );
        let bump = 0.02 * radius * gg_engine::math::libm::sin(5.0 * turn + 9.0 * v);
        dvec3(
            reach * sin,
            tall * 0.86 + 0.1 * radius * v + bump * v,
            reach * cos,
        )
    });
    [Mesh::turned_from(&line, 48), earth]
}

/// A shrub 1.2 m tall in a clay pot, its foot about the origin.
pub(super) fn potted_shrub() -> Model {
    let mut model = Model::default();
    let [vessel, inside] = pot(0.3);
    model.add(&terracotta(), vessel);
    model.add(&earth(), inside);
    let [stems, blades] = leaves::shrub(dvec3(0.0, 0.44, 0.0), 1.15, 15, 0.17, 3);
    model.add(&leaves::bark(), stems);
    model.add(&leaves::material(), blades);
    model
}

/// The surface of a clipped hedge along X, `long` by `tall`, its foot at the origin: U along it, and V
/// from its front's foot over its top. Its ends are alike, so that another goes on from it.
fn clipped(long: f64, tall: f64, clumps: i64) -> impl Fn(f64, f64) -> DVec3 {
    move |u, v| {
        let turn = std::f64::consts::PI * v;
        let leafy = cloud(dvec2(u, v), [clumps * 5, 7], 3, 503);
        let clump = cloud(dvec2(u, 0.5), [clumps, 1], 2, 509);
        let high = tall * (0.88 + 0.12 * clump) + 0.2 * leafy;
        let (sin, cos) = (
            gg_engine::math::libm::sin(turn),
            gg_engine::math::libm::cos(turn),
        );
        let square = sin.abs().sqrt();
        dvec3(long * (u - 0.5), high * square, (0.8 + 0.35 * leafy) * cos)
    }
}

/// A hedge as a distance shows it, without a leaf to be seen.
pub(super) fn far_hedge(long: f64, tall: f64) -> Mesh {
    Mesh::surface(110, 11, clipped(long, tall, 17))
}

/// A length of a laurel hedge, `long` by `tall`, for a row of them: what's dark within, then the
/// leaves over its front and top.
pub(super) fn hedge(long: f64, tall: f64) -> [Mesh; 2] {
    let face = clipped(long, tall, 2);
    let mut leaves = Mesh::default();
    for leaf in 0..1300 {
        let of = |salt: u64| chance(leaf, 0, salt);
        // Four fifths of them are over its front, alike by height, and the rest on its top.
        let place = 1.25 * of(523);
        let high = mix(0.05, 1.0, place.min(1.0));
        let front = gg_engine::math::libm::asin(high * high) / std::f64::consts::PI;
        let top = 0.6 * (place - 1.0).max(0.0);
        let (u, v) = (of(521), front + top);
        let at = face(u, v);
        let (along, over) = (face(u + 0.01, v) - at, face(u, v + 0.01) - at);
        let out = along.cross(over).normalize();
        // Each lies over the hedge's face, its tip out from it and a little up.
        let side = along.normalize() * mix(-1.0, 1.0, of(541));
        let way = out * mix(0.25, 0.9, of(547)) + side + DVec3::Y * mix(-0.5, 0.7, of(557));
        let up = (out + DVec3::Y * 0.6 + side * mix(-0.4, 0.4, of(563))).normalize();
        let shade = mix(0.55, 1.0, of(569));
        let tint = dvec3(mix(0.75, 1.0, of(571)) * shade, shade, 0.9 * shade);
        let card = leaves::far_leaf(at - out * 0.02, way, up, mix(0.12, 0.19, of(577)), 0.5);
        leaves.add(card.tinted(tint));
    }
    [Mesh::surface(18, 9, face), leaves]
}

pub(super) fn hedge_green() -> Material {
    Material::new("Hedge", [0.024, 0.05, 0.014], 0.95)
}

pub(super) fn oak_wood() -> Material {
    Material {
        colors: Some("oak"),
        ..Material::new("Oak", [1.0; 3], 0.42)
    }
}

pub(super) fn terracotta() -> Material {
    Material::new("Terracotta", srgb(0xb0643f), 0.8)
}

pub(super) fn earth() -> Material {
    Material::new("Earth", [0.055, 0.036, 0.024], 0.95)
}
