//! Gradient noise for terrain: Perlin's, summed over octaves, read as the share of places below.
//!
//! Determinism: integer hashes, `floor`, and IEEE adds and multiplies only, so every platform makes
//! the same values, bit for bit. Places are `f64` lattice coordinates: exact to a 2^-17 of a cell
//! at 68 billion tiles out.

use crate::tile_gen::mix;

/// Octaves summed, each with half the period and half the strength of the last.
const OCTAVES: u32 = 4;

/// The eight directions a lattice point's gradient may take.
const GRADIENTS: [(f32, f32); 8] = {
    const S: f32 = std::f32::consts::FRAC_1_SQRT_2;
    [
        (1.0, 0.0),
        (-1.0, 0.0),
        (0.0, 1.0),
        (0.0, -1.0),
        (S, S),
        (-S, S),
        (S, -S),
        (-S, -S),
    ]
};

/// Perlin's quintic curve: from 0 to 1 with no slope or bend at either end.
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Gradient noise of `seed` at `x`, `y`, in lattice cells: about -0.7 to 0.7, 0 at each lattice
/// point.
pub(crate) fn gradient(seed: u64, x: f64, y: f64) -> f32 {
    let (cell_x, cell_y) = (x.floor(), y.floor());
    let (fx, fy) = ((x - cell_x) as f32, (y - cell_y) as f32);
    // Saturating casts: past i64's lattice, the edge's points repeat.
    let (ix, iy) = (cell_x as i64, cell_y as i64);
    let dot = |dx: i64, dy: i64| {
        let hash = mix(seed ^ mix(ix.wrapping_add(dx) as u64 ^ mix(iy.wrapping_add(dy) as u64)));
        let (gx, gy) = GRADIENTS[(hash >> 61) as usize];
        gx * (fx - dx as f32) + gy * (fy - dy as f32)
    };
    let (u, v) = (fade(fx), fade(fy));
    let top = lerp(dot(0, 0), dot(1, 0), u);
    let bottom = lerp(dot(0, 1), dot(1, 1), u);
    lerp(top, bottom, v)
}

/// Four octaves of [`gradient`] at `x`, `y`, in tiles, the first's lattice `period` tiles apart:
/// about -0.7 to 0.7.
pub(crate) fn octaves(seed: u64, x: f64, y: f64, period: f64) -> f32 {
    let mut sum = 0.0;
    let mut strength = 1.0;
    let mut scale = 1.0 / period;
    let mut seed = seed;
    for _ in 0..OCTAVES {
        sum += gradient(seed, x * scale, y * scale) * strength;
        strength *= 0.5;
        scale *= 2.0;
        seed = mix(seed);
    }
    // 1 + 1/2 + 1/4 + 1/8.
    sum / 1.875
}

/// The share of places whose [`octaves`] are below `value`, from 0 to 1: its measured quantiles,
/// joined by lines.
pub(crate) fn share(value: f32) -> f32 {
    let at = QUANTILES.partition_point(|&(quantile, _)| quantile < value);
    match at {
        0 => 0.0,
        at if at == QUANTILES.len() => 1.0,
        at => {
            let ((low, from), (high, to)) = (QUANTILES[at - 1], QUANTILES[at]);
            from + (to - from) * (value - low) / (high - low)
        }
    }
}

/// [`octaves`]' values and the shares of places below each, from the least to the most: measured
/// over 5 million places, made symmetric, finer in the tails, and its ends the noise's bounds.
const QUANTILES: [(f32, f32); 41] = [
    (-0.7500, 0.0),
    (-0.4060, 0.0002),
    (-0.3862, 0.0005),
    (-0.3694, 0.001),
    (-0.3506, 0.002),
    (-0.3294, 0.004),
    (-0.3099, 0.007),
    (-0.2964, 0.01),
    (-0.2799, 0.015),
    (-0.2673, 0.02),
    (-0.2478, 0.03),
    (-0.2262, 0.045),
    (-0.2065, 0.0625),
    (-0.1788, 0.09375),
    (-0.1566, 0.125),
    (-0.1208, 0.1875),
    (-0.0915, 0.25),
    (-0.0656, 0.3125),
    (-0.0421, 0.375),
    (-0.0204, 0.4375),
    (0.0000, 0.5),
    (0.0204, 0.5625),
    (0.0421, 0.625),
    (0.0656, 0.6875),
    (0.0915, 0.75),
    (0.1208, 0.8125),
    (0.1566, 0.875),
    (0.1788, 0.90625),
    (0.2065, 0.9375),
    (0.2262, 0.955),
    (0.2478, 0.97),
    (0.2673, 0.98),
    (0.2799, 0.985),
    (0.2964, 0.99),
    (0.3099, 0.993),
    (0.3294, 0.996),
    (0.3506, 0.998),
    (0.3694, 0.999),
    (0.3862, 0.9995),
    (0.4060, 0.9998),
    (0.7500, 1.0),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Prints the quantiles of [`octaves`] over a large area, to write [`QUANTILES`].
    #[test]
    #[ignore = "measures QUANTILES"]
    fn measure_quantiles() {
        let mut values = Vec::new();
        for seed in 0..32u64 {
            for y in 0..400 {
                for x in 0..400 {
                    let (x, y) = (f64::from(x) * 3.1 + 0.5, f64::from(y) * 3.1 + 0.5);
                    values.push(octaves(mix(seed), x, y, 37.0));
                }
            }
        }
        values.sort_by(f32::total_cmp);
        let shares = [
            0.0002, 0.0005, 0.001, 0.002, 0.004, 0.007, 0.01, 0.015, 0.02, 0.03, 0.045, 0.0625,
            0.09375, 0.125, 0.1875, 0.25, 0.3125, 0.375, 0.4375, 0.5,
        ];
        let quantiles: Vec<String> = (shares.iter())
            .map(|share| {
                let index = (share * (values.len() - 1) as f64) as usize;
                let high = values.len() - 1 - index;
                format!("({share}, {:.4}, {:.4})", values[index], values[high])
            })
            .collect();
        println!("{}", quantiles.join("\n"));
    }
}
