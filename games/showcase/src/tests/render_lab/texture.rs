//! Small textures made in code, each repeating without a seam unless it says otherwise.

use std::f64::consts::TAU;

use gg_engine::math::{DVec2, DVec3, dvec2, dvec3, libm};

use super::glb::Texture;

/// A texture's file's stem, and what makes it.
type Made = (&'static str, fn() -> Texture);

/// Each texture the models' materials name.
pub(super) const ALL: [Made; 9] = [
    ("asphalt", || normals(384, 7.0, wet_asphalt)),
    ("grit", || {
        normals(256, 1.6, |at| 0.003 * cloud(at, [90, 90], 2, 101))
    }),
    ("leaf", || super::leaves::texture(128)),
    ("marble", || colors(512, marble)),
    ("oak", || colors(512, oak)),
    ("plaster", || normals(512, 2.0, plaster)),
    ("rain", || {
        roughnesses(512, |at| mix(0.55, 0.05, wetness(at)))
    }),
    ("stone", || colors(512, concrete)),
    ("weave", || normals(128, 0.02, |at| weave(at, 0.02))),
];

/// A pseudo-random number from 0 to 1 of `x`, `y` and `seed`.
pub(super) fn chance(x: i64, y: i64, seed: u64) -> f64 {
    // SplitMix64's finish over the three.
    let mut bits = (x as u64)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add((y as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f))
        .wrapping_add(seed.wrapping_mul(0x1656_67b1_9e37_79f9));
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((bits ^ (bits >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}

pub(super) fn smoothstep(low: f64, high: f64, at: f64) -> f64 {
    let at = ((at - low) / (high - low)).clamp(0.0, 1.0);
    at * at * (3.0 - 2.0 * at)
}

pub(super) fn mix(from: f64, to: f64, by: f64) -> f64 {
    from + (to - from) * by
}

/// Smooth noise from 0 to 1 with a cell a unit, repeating every `period` cells across and down.
fn noise(at: DVec2, period: [i64; 2], seed: u64) -> f64 {
    let cell = at.floor();
    let part = at - cell;
    let [x, y] = [cell.x as i64, cell.y as i64];
    let corner = |i: i64, j: i64| {
        chance(
            (x + i).rem_euclid(period[0]),
            (y + j).rem_euclid(period[1]),
            seed,
        )
    };
    let ease = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v) = (ease(part.x), ease(part.y));
    let low = mix(corner(0, 0), corner(1, 0), u);
    mix(low, mix(corner(0, 1), corner(1, 1), u), v)
}

/// `octaves` of [`noise`], each half as strong and twice as fine as the last, from 0 to 1 about a
/// half. `at` runs from 0 to 1 over the texture, which `cells` of the first octave cross.
pub(super) fn cloud(at: DVec2, cells: [i64; 2], octaves: u32, seed: u64) -> f64 {
    let (mut sum, mut weight, mut all) = (0.0, 1.0, 0.0);
    let mut cells = cells;
    for octave in 0..octaves {
        let place = at * dvec2(cells[0] as f64, cells[1] as f64);
        sum += weight * noise(place, cells, seed + u64::from(octave));
        all += weight;
        weight *= 0.5;
        cells = cells.map(|count| count * 2);
    }
    sum / all
}

fn encoded(linear: f64) -> u8 {
    let linear = linear.clamp(0.0, 1.0);
    let encoded = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * libm::pow(linear, 1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

/// A texture of the linear colors `color` gives over U and V from 0 to 1.
pub(super) fn colors(size: u32, color: impl Fn(DVec2) -> DVec3) -> Texture {
    let texels = places(size).flat_map(|at| color(at).to_array().map(encoded));
    Texture {
        size,
        channels: 3,
        texels: texels.collect(),
    }
}

/// A texture of the roughnesses `roughness` gives, with no metal.
pub(super) fn roughnesses(size: u32, roughness: impl Fn(DVec2) -> f64) -> Texture {
    let bytes = |at| {
        [
            255,
            (roughness(at).clamp(0.0, 1.0) * 255.0).round() as u8,
            0,
        ]
    };
    Texture {
        size,
        channels: 3,
        texels: places(size).flat_map(bytes).collect(),
    }
}

/// The normal map of the heights `height` gives, in meters, on a texture `meters` across.
pub(super) fn normals(size: u32, meters: f64, height: impl Fn(DVec2) -> f64) -> Texture {
    let heights: Vec<f64> = places(size).map(height).collect();
    let side = size as usize;
    let texel = meters / f64::from(size);
    let mut texels = Vec::with_capacity(side * side * 3);
    for y in 0..side {
        for x in 0..side {
            let of = |x: usize, y: usize| heights[(y % side) * side + x % side];
            let across = (of(x + 1, y) - of(x + side - 1, y)) / (2.0 * texel);
            // Rows go down the image, and glTF's bitangent up it.
            let up = (of(x, y + side - 1) - of(x, y + 1)) / (2.0 * texel);
            let normal = dvec3(-across, -up, 1.0).normalize();
            texels.extend(
                normal
                    .to_array()
                    .map(|part| ((part + 1.0) / 2.0 * 255.0).round() as u8),
            );
        }
    }
    Texture {
        size,
        channels: 3,
        texels,
    }
}

/// The middles of a texture's texels over U and V from 0 to 1, row by row.
fn places(size: u32) -> impl Iterator<Item = DVec2> {
    let place = move |at: u32| (f64::from(at) + 0.5) / f64::from(size);
    (0..size).flat_map(move |y| (0..size).map(move |x| dvec2(place(x), place(y))))
}

/// Troweled lime plaster's heights, on a texture 2 m across.
pub(super) fn plaster(at: DVec2) -> f64 {
    let sweeps = cloud(at, [5, 7], 3, 11);
    let grain = cloud(at, [48, 48], 2, 23);
    0.012 * sweeps + 0.0016 * grain
}

/// Oak's color: `at.x` runs along the grain. 1 is the pale wood between its lines.
pub(super) fn oak(at: DVec2) -> DVec3 {
    let bend = cloud(at, [2, 6], 3, 31);
    let lines = cloud(dvec2(at.x, at.y + 0.05 * bend), [1, 34], 3, 41);
    let pores = cloud(at, [12, 160], 2, 47);
    let shade = 0.55 * lines + 0.25 * bend + 0.2 * smoothstep(0.35, 0.6, pores);
    let shade = smoothstep(0.25, 0.75, shade);
    dvec3(0.24, 0.125, 0.055).lerp(dvec3(0.47, 0.29, 0.155), shade)
}

/// Polished stone's color: veins through clouds, from its ground's dark to 1.
pub(super) fn marble(at: DVec2) -> DVec3 {
    let warp = dvec2(cloud(at, [3, 3], 4, 53), cloud(at, [3, 3], 4, 59)) - 0.5;
    let veins = |cells: f64, seed: u64, sharp: f64| {
        let through = cloud(at + warp * 0.35, [cells as i64, cells as i64], 3, seed);
        libm::pow(1.0 - (2.0 * through - 1.0).abs(), sharp)
    };
    let body = 0.72 + 0.28 * cloud(at + warp * 0.2, [4, 4], 5, 61);
    let vein = 0.55 * veins(2.0, 67, 26.0) + 0.3 * veins(5.0, 71, 30.0);
    dvec3(1.0, 0.985, 0.95) * (body * (1.0 - vein)).clamp(0.0, 1.0)
}

/// Cast concrete's or sawn stone's color, about 1: clouds, and a fine grain.
pub(super) fn concrete(at: DVec2) -> DVec3 {
    let body = 0.72 + 0.28 * cloud(at, [3, 3], 6, 73);
    let grain = 0.88 + 0.12 * cloud(at, [64, 64], 2, 79);
    dvec3(1.0, 0.99, 0.965) * body * grain
}

/// How much water stands on the street at a place on its texture: 1 in a puddle, 0 on stones that
/// stand out of it.
fn wetness(at: DVec2) -> f64 {
    let hollows = cloud(at, [4, 4], 4, 83);
    let puddles = smoothstep(0.52, 0.60, hollows);
    let damp = 0.55 * smoothstep(0.3, 0.55, cloud(at, [9, 9], 3, 89));
    puddles.max(damp)
}

/// Asphalt's heights under a film of rain, on a texture 7 m across: chippings, drowned in puddles.
fn wet_asphalt(at: DVec2) -> f64 {
    let chippings = cloud(at, [170, 170], 1, 97);
    let waves = cloud(at, [14, 14], 2, 91);
    let dry = 1.0 - smoothstep(0.6, 1.0, wetness(at));
    0.0036 * chippings * dry + 0.0014 * waves * dry
}

/// A plain weave's heights, on a texture 16 threads each way across `meters`.
pub(super) fn weave(at: DVec2, meters: f64) -> f64 {
    const THREADS: f64 = 16.0;
    let place = at * THREADS;
    let thread = meters / THREADS;
    let round = |along: f64| libm::sin(along * TAU / 2.0).abs();
    let over = libm::sin(place.x * TAU / 2.0) * libm::sin(place.y * TAU / 2.0);
    // Threads up are on top on one color of a checkerboard, and threads across on the other.
    let square = (place.x.floor() + place.y.floor()) as i64;
    let up = if square % 2 == 0 { 1.0 } else { -1.0 };
    let on_top = smoothstep(-0.25, 0.25, over.abs() * up);
    thread * 0.35 * mix(round(place.y), round(place.x), on_top)
}
