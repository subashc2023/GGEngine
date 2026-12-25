//! Leaves as masked cards: the texture one is cut from, and the plants they grow on.

use std::f64::consts::{PI, TAU};

use gg_engine::math::{DAffine3, DMat3, DVec2, DVec3, dvec2, dvec3, libm};

use super::glb::{Material, Texture};
use super::mesh::Mesh;
use super::texture::{chance, cloud, mix, smoothstep};

/// How wide a leaf of [`texture`] is at each place along it, as a share of the card's half.
fn half_width(along: f64) -> f64 {
    // An egg's outline, round at its widest two fifths of the way up, whose tip is drawn out.
    let at = ((along - 0.03) / 0.97).clamp(0.0, 1.0);
    let (rise, fall) = (0.62, 0.95);
    let most = libm::pow(rise, rise) * libm::pow(fall, fall) / libm::pow(rise + fall, rise + fall);
    let egg = libm::pow(at, rise) * libm::pow(1.0 - at, fall) / most;
    0.92 * egg * (1.0 - 0.35 * smoothstep(0.7, 0.95, at))
}

/// A leaf, its stalk at the bottom middle and its tip at the top: veins paler than its blade, and
/// clear round it. Its colors go on past its edge, so that no level blends in another's.
pub(super) fn texture(size: u32) -> Texture {
    let mut texels = Vec::with_capacity((size * size * 4) as usize);
    let texel = 1.0 / f64::from(size);
    for y in 0..size {
        for x in 0..size {
            let across = 2.0 * (f64::from(x) + 0.5) * texel - 1.0;
            let along = 1.0 - (f64::from(y) + 0.5) * texel;
            let edge = half_width(along);
            let stalk = 0.035 * (1.0 - smoothstep(0.1, 0.16, along));
            let inside = (edge.max(stalk) - across.abs()) / (2.0 * texel);
            let alpha = (inside * 0.5 + 0.5).clamp(0.0, 1.0);
            // A midrib, and side veins that lean toward the tip.
            let rib = 1.0 - smoothstep(0.012, 0.045, across.abs());
            let slant = (along - 0.42 * across.abs()) * 9.0;
            let near = (slant - slant.floor() - 0.5).abs();
            let side =
                0.55 * smoothstep(0.42, 0.5, near) * (1.0 - smoothstep(0.7, 1.0, across.abs()));
            let vein = rib.max(side);
            let mottle = cloud(dvec2(across * 0.5 + 0.5, along), [5, 5], 3, 131);
            let blade = dvec3(0.045, 0.125, 0.018).lerp(dvec3(0.085, 0.185, 0.03), mottle);
            let color = blade.lerp(dvec3(0.19, 0.29, 0.08), 0.65 * vein);
            let encoded = |linear: f64| {
                (255.0 * (1.055 * libm::pow(linear, 1.0 / 2.4) - 0.055)).round() as u8
            };
            texels.extend(color.to_array().map(encoded));
            texels.push((alpha * 255.0).round() as u8);
        }
    }
    Texture {
        size,
        channels: 4,
        texels,
    }
}

/// What a leaf is made of.
///
/// About half of what a leaf scatters comes out of its other side. That light has gone through all
/// of its green, which takes most of its blue.
pub(super) fn material() -> Material {
    Material {
        colors: Some("leaf"),
        masked: true,
        double_sided: true,
        through: Some((0.5, dvec3(1.0, 1.0, 0.6))),
        ..Material::new("Leaf", [1.0; 3], 0.45)
    }
}

/// One leaf `length` long that leaves `at` along `way`, its blade's top toward `up`, drooping by
/// `droop` and folded a little along its midrib.
pub(super) fn leaf(at: DVec3, way: DVec3, up: DVec3, length: f64, wide: f64, droop: f64) -> Mesh {
    // As many rows as the bend shows.
    let rows = if droop > 1.0 || length > 0.2 {
        7
    } else if length > 0.1 {
        3
    } else {
        2
    };
    let columns = if wide > 0.6 && length > 0.2 {
        6
    } else if length > 0.1 {
        2
    } else {
        1
    };
    // A narrow blade is folded so little that one strip shows it.
    let columns = if wide < 0.1 { 1 } else { columns };
    blade(at, way, up, [length, wide, droop], [columns, rows])
}

/// A [`leaf`] seen from afar: one flat card.
pub(super) fn far_leaf(at: DVec3, way: DVec3, up: DVec3, length: f64, wide: f64) -> Mesh {
    blade(at, way, up, [length, wide, 0.0], [1, 1])
}

/// A leaf of a `length`, how wide it is as a share of that and its droop, in columns and rows.
fn blade(
    at: DVec3,
    way: DVec3,
    up: DVec3,
    [length, wide, droop]: [f64; 3],
    [columns, rows]: [usize; 2],
) -> Mesh {
    let way = way.normalize();
    let across = way.cross(up).normalize();
    let up = across.cross(way);
    let turn = DAffine3::from_mat3_translation(DMat3::from_cols(across, way, up), at);
    let half = length * wide / 2.0;
    let mut leaf = Mesh::surface(columns, rows, |u, v| {
        let side = 2.0 * u - 1.0;
        // Its midrib bends down as an arc of a circle, its middle lying lowest across.
        let bend = droop * v;
        let along = if droop.abs() < 1e-6 {
            dvec2(v, 0.0)
        } else {
            dvec2(libm::sin(bend), libm::cos(bend) - 1.0) / droop
        };
        let cup = 0.16 * half * side * side + 0.02 * length * libm::sin(9.0 * v + 2.0 * side);
        dvec3(half * side, length * along.x, length * along.y + cup)
    });
    for vertex in &mut leaf.vertices {
        vertex.uv.y = 1.0 - vertex.uv.y;
    }
    leaf.placed(turn)
}

/// A way out from a stem that points along `stem`, `turn` round it and `lean` away from it.
fn out(stem: DVec3, turn: f64, lean: f64) -> DVec3 {
    let side = stem.any_orthonormal_vector();
    let other = stem.cross(side);
    let round = side * libm::cos(turn) + other * libm::sin(turn);
    (stem * libm::cos(lean) + round * libm::sin(lean)).normalize()
}

/// A leafy twig along `path`: a leaf each `every` meters, spiraling, `length` long. The stem, then
/// the leaves.
pub(super) fn twig(path: &[DVec3], every: f64, length: f64, wide: f64, seed: i64) -> [Mesh; 2] {
    let last = path.len() - 1;
    let thick = length * 0.022;
    let stem = Mesh::tube(
        path,
        |at| mix(thick * 1.4, thick * 0.6, at as f64 / last as f64),
        5,
    );
    let mut leaves = Mesh::default();
    let (mut walked, mut next, mut count) = (0.0, every * 0.5, 0_i64);
    for pair in path.windows(2) {
        let reach = pair[0].distance(pair[1]);
        while next < walked + reach {
            let at = pair[0].lerp(pair[1], (next - walked) / reach);
            let stem = (pair[1] - pair[0]) / reach;
            let turn = 2.399_963 * count as f64 + 0.7 * chance(count, seed, 137);
            let lean = mix(0.75, 1.2, chance(count, seed, 139));
            let way = (out(stem, turn, lean) + DVec3::Y * 0.12).normalize();
            let size = length * mix(0.72, 1.08, chance(count, seed, 149));
            let droop = mix(0.25, 0.9, chance(count, seed, 151));
            let shade = mix(0.72, 1.0, chance(count, seed, 157));
            let tint = dvec3(
                mix(0.8, 1.0, chance(count, seed, 163)) * shade,
                shade,
                shade,
            );
            leaves.add(leaf(at, way, DVec3::Y, size, wide, droop).tinted(tint));
            next += every;
            count += 1;
        }
        walked += reach;
    }
    let tip = (path[last] - path[last - 1]).normalize();
    leaves.add(leaf(path[last], tip, DVec3::Y, length * 0.8, wide, 0.4));
    [stem, leaves]
}

/// A shrub of `height` above `at`, on `stems` that part and lean out: the stems, then the leaves.
pub(super) fn shrub(at: DVec3, height: f64, stems: usize, leaf: f64, seed: i64) -> [Mesh; 2] {
    let (mut wood, mut leaves) = (Mesh::default(), Mesh::default());
    for stem in 0..stems as i64 {
        let turn = TAU * (stem as f64 + 0.6 * chance(stem, seed, 167)) / stems as f64;
        let reach = height * mix(0.18, 0.5, chance(stem, seed, 173));
        let tall = height * mix(0.62, 1.0, chance(stem, seed, 179));
        let way = dvec3(libm::sin(turn), 0.0, libm::cos(turn));
        let line: Vec<DVec3> = (0..=8)
            .map(|step| f64::from(step) / 8.0)
            .map(|t| {
                at + way * (reach * libm::pow(t, 1.6) + 0.01)
                    + DVec3::Y * (tall * libm::sin(t * PI * 0.47))
            })
            .collect();
        let [bark, green] = twig(&line, leaf * 0.3, leaf, 0.46, seed * 31 + stem);
        wood.add(bark);
        leaves.add(green);
    }
    [wood, leaves]
}

pub(super) fn bark() -> Material {
    Material::new("Stem", [0.11, 0.105, 0.045], 0.7)
}

/// A vine that hangs from `at` by `length`, out toward `way` first.
pub(super) fn vine(at: DVec3, way: DVec2, length: f64, leaf: f64, seed: i64) -> [Mesh; 2] {
    let line: Vec<DVec3> = (0..=9)
        .map(|step| f64::from(step) / 9.0)
        .map(|t| {
            let sway = 0.05 * length * libm::sin(5.0 * t + seed as f64) * t;
            let out = way * (1.0 - libm::exp(-6.0 * t)) + way.perp() * sway;
            at + dvec3(
                out.x,
                0.06 * libm::sin(PI * (4.0 * t).min(1.0)) - length * t,
                out.y,
            )
        })
        .collect();
    twig(&line, leaf * 0.42, leaf, 0.62, seed)
}

/// A plant of `count` broad leaves about `length` long, each on a stalk of its own out of `at`: the
/// stalks, then the leaves.
pub(super) fn broad(at: DVec3, count: i64, length: f64, seed: i64) -> [Mesh; 2] {
    let (mut stalks, mut leaves) = (Mesh::default(), Mesh::default());
    for stalk in 0..count {
        let of = |salt: u64| chance(stalk, seed, salt);
        let turn = 2.399_963 * stalk as f64 + 0.4 * of(181);
        let old = stalk as f64 / count as f64;
        let way = dvec3(libm::sin(turn), 0.0, libm::cos(turn));
        let reach = length * mix(0.35, 1.25, old) * mix(0.85, 1.1, of(191));
        let tall = length * mix(1.75, 0.75, old) * mix(0.9, 1.1, of(193));
        let line: Vec<DVec3> = (0..=6)
            .map(|step| f64::from(step) / 6.0)
            .map(|t| {
                at + way * (0.012 + reach * t * t) + DVec3::Y * (tall * libm::sin(t * PI * 0.5))
            })
            .collect();
        stalks.add(Mesh::tube(
            &line,
            |at| mix(0.0055, 0.0032, at as f64 / 6.0),
            6,
        ));
        let out = (way + DVec3::Y * mix(0.25, -0.35, old)).normalize();
        let size = length * mix(0.7, 1.05, of(197));
        let shade = mix(0.65, 1.0, of(199));
        let blade = leaf(line[6], out, DVec3::Y, size, 0.72, mix(0.5, 1.0, of(211)));
        leaves.add(blade.tinted(dvec3(0.85, 1.0, 0.9) * shade));
    }
    [stalks, leaves]
}

/// A tuft of `count` long blades about `length` long out of `at`, arching over.
pub(super) fn tuft(at: DVec3, count: i64, length: f64, seed: i64) -> Mesh {
    let mut blades = Mesh::default();
    for blade in 0..count {
        let of = |salt: u64| chance(blade, seed, salt);
        let turn = 2.399_963 * blade as f64 + 0.5 * of(223);
        let lean = mix(0.12, 0.75, of(227));
        let way = dvec3(
            libm::sin(turn) * libm::sin(lean),
            libm::cos(lean),
            libm::cos(turn) * libm::sin(lean),
        );
        let foot = at + dvec3(way.x, 0.0, way.z) * 0.05;
        let up = (DVec3::Y - way * way.y + dvec3(1e-3, 0.0, 0.0)).normalize();
        let size = length * mix(0.6, 1.05, of(229));
        let droop = mix(0.9, 2.1, of(233)) * lean.max(0.35) * 1.5;
        let shade = mix(0.7, 1.0, of(239));
        let tint = dvec3(shade, shade, mix(0.5, 1.0, of(241)) * shade);
        blades.add(leaf(foot, way, up, size, 0.062, droop).tinted(tint));
    }
    blades
}
