//! The coat's tables against their integrals, which `GG_UPDATE_REFERENCES=1` writes them from.
//!
//! Writing them takes about a minute in a release build (`cargo test --release -p gg-renderer --lib
//! ggx_coat`), and an hour in a debug one. Otherwise the test checks some of their entries.

use std::f64::consts::TAU;
use std::sync::LazyLock;

use gg_core::math::libm;

use super::{COAT_SLICES, GGX_COAT, GGX_COAT_MEAN, GGX_COAT_RISE_MEANS, GGX_E, GGX_E_AVG};

/// Cycles' tables of GGX's albedo, [`GGX_E`] and [`GGX_E_AVG`], in f64.
static GGX_TABLES: LazyLock<[Vec<f64>; 2]> = LazyLock::new(|| {
    [&GGX_E[..], &GGX_E_AVG[..]].map(|table| table.iter().copied().map(f64::from).collect())
});

/// `table`, of `rows` rows of 32 entries from `first`, at `x` across and `y` down, 0 to 1 each,
/// linear between its entries, as Cycles' `lookup_table_read_2D` reads its tables.
pub(crate) fn read(table: &[f64], first: usize, rows: usize, x: f64, y: f64) -> f64 {
    let y = y.clamp(0.0, 1.0) * (rows - 1) as f64;
    let row = (y as usize).min(rows - 1);
    let next_row = (row + 1).min(rows - 1);
    let x = x.clamp(0.0, 1.0) * 31.0;
    let column = (x as usize).min(31);
    let next_column = (column + 1).min(31);
    let at = |row: usize, column: usize| table[first + 32 * row + column];
    let across = x - column as f64;
    let low = at(row, column) + (at(row, next_column) - at(row, column)) * across;
    let high = at(next_row, column) + (at(next_row, next_column) - at(next_row, column)) * across;
    low + (high - low) * (y - row as f64)
}

/// GGX's albedo at a cosine of `mu` and `roughness`, as ggx_albedo.slang's `ggx_albedo` reads it.
pub(crate) fn ggx_albedo(mu: f64, roughness: f64) -> f64 {
    read(&GGX_TABLES[0], 0, 32, roughness, mu.clamp(0.0, 1.0).sqrt())
}

/// GGX's mean albedo at `roughness`, as ggx_albedo.slang's `ggx_mean_albedo` reads it.
fn ggx_mean_albedo(roughness: f64) -> f64 {
    read(&GGX_TABLES[1], 0, 1, roughness, 0.0)
}

/// The IOR of slice `slice` of z: ((IOR - 1) / (IOR + 1))^(1/2) is `slice` / 31.
pub(crate) fn ior_of_slice(slice: usize) -> f64 {
    let z2 = (slice as f64 / 31.0) * (slice as f64 / 31.0);
    (1.0 + z2) / (1.0 - z2)
}

/// The share a dielectric of relative IOR `eta` reflects at a cosine of `c`, unpolarized.
pub(crate) fn fresnel(c: f64, eta: f64) -> f64 {
    let t2 = 1.0 - (1.0 - c * c) / (eta * eta);
    if t2 <= 0.0 {
        return 1.0;
    }
    let t = t2.sqrt();
    let s = (c - eta * t) / (c + eta * t);
    let p = (eta * c - t) / (eta * c + t);
    0.5 * (s * s + p * p)
}

/// dielectric.slang's `dielectric_again` of the dielectric of IOR `eta`, its F0 its IOR's.
pub(crate) fn again(eta: f64, mu: f64, roughness: f64) -> f64 {
    let albedo = ggx_albedo(mu, roughness);
    let mean = ggx_mean_albedo(roughness);
    let f0 = ((eta - 1.0) / (eta + 1.0)) * ((eta - 1.0) / (eta + 1.0));
    let real = (eta - 1.0) / (4.08567 + 1.00071 * eta);
    let fresnel = f0 + (1.0 - f0) * ((real - f0) / (1.0 - f0)).clamp(0.0, 1.0);
    let tinted = fresnel * mean / (1.0 - fresnel * (1.0 - mean));
    tinted * ((1.0 - albedo) / albedo)
}

/// What GGX of `roughness` reflects of light from a way at a cosine of `mu`, scattering once, its
/// Fresnel a dielectric's of IOR `eta`: Smith's height-correlated masking, integrated by the
/// midpoint rule, `steps` by `steps`, over the unit square that maps uniformly onto the normals
/// visible from that way (Dupuy and Benyoub's spherical caps). Within 6e-5 at 512 steps.
pub(crate) fn once(roughness: f64, mu: f64, eta: f64, steps: u32) -> f64 {
    let alpha = roughness * roughness;
    let lambda = |z: f64, xy2: f64| {
        let tangent2 = xy2 / (z * z);
        0.5 * ((1.0 + alpha * alpha * tangent2).sqrt() - 1.0)
    };
    let v = [(1.0 - mu * mu).max(0.0).sqrt(), 0.0, mu];
    let lambda_v = lambda(v[2], v[0] * v[0]);
    let stretched = {
        let s = [alpha * v[0], 0.0, v[2]];
        let length = (s[0] * s[0] + s[2] * s[2]).sqrt();
        [s[0] / length, 0.0, s[2] / length]
    };
    let mut sum = 0.0;
    for i in 0..steps {
        let phi = TAU * (f64::from(i) + 0.5) / f64::from(steps);
        let (sin_phi, cos_phi) = (libm::sin(phi), libm::cos(phi));
        for j in 0..steps {
            let u = (f64::from(j) + 0.5) / f64::from(steps);
            let z = (1.0 - u) * (1.0 + stretched[2]) - stretched[2];
            let sine = (1.0 - z * z).clamp(0.0, 1.0).sqrt();
            let h = [
                sine * cos_phi + stretched[0],
                sine * sin_phi,
                z + stretched[2],
            ];
            let m = [alpha * h[0], alpha * h[1], h[2].max(0.0)];
            let length = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt();
            let m = m.map(|c| c / length);
            let c = v[0] * m[0] + v[2] * m[2];
            let l = [2.0 * c * m[0] - v[0], 2.0 * c * m[1], 2.0 * c * m[2] - v[2]];
            if l[2] <= 0.0 {
                continue;
            }
            let lambda_l = lambda(l[2], l[0] * l[0] + l[1] * l[1]);
            sum += fresnel(c, eta) * (1.0 + lambda_v) / (1.0 + lambda_v + lambda_l);
        }
    }
    sum / f64::from(steps * steps)
}

/// The coat's albedo, from dielectric.slang's `coat_albedo_at` in f64: that of IOR `eta` and
/// `roughness`, for light from a way at a cosine of `mu`.
pub(crate) fn coat_albedo(eta: f64, mu: f64, roughness: f64) -> f64 {
    static TABLE: LazyLock<Vec<f64>> =
        LazyLock::new(|| GGX_COAT.iter().copied().map(f64::from).collect());
    if eta == 1.0 {
        return 0.0;
    }
    let z = (((eta - 1.0) / (eta + 1.0)).sqrt() * 31.0).min((COAT_SLICES - 1) as f64);
    let slice = (z as usize).min(COAT_SLICES - 2);
    let y = mu.clamp(0.0, 1.0).sqrt();
    let [low, high] = [slice, slice + 1].map(|slice| read(&TABLE, 1024 * slice, 32, roughness, y));
    (1.0 + again(eta, mu, roughness)) * (low + (high - low) * (z - slice as f64))
}

/// The cosine of row `row` of a slice: its square root is `row` / 31, kept to 1e-4 at least, as
/// Cycles' tables keep theirs.
pub(crate) fn mu_of_row(row: usize) -> f64 {
    ((row as f64 / 31.0) * (row as f64 / 31.0)).max(1e-4)
}

/// The coat's mean albedo at column `column` of slice `slice` of `table`: 2 ∫ A(mu) mu dmu, A as
/// dielectric.slang's `coat_albedo` reads it, linear between rows in mu's square root.
fn mean(table: &[f64], slice: usize, column: usize) -> f64 {
    const STEPS: u32 = 8192;
    let (eta, roughness) = (ior_of_slice(slice), column as f64 / 31.0);
    // In y, mu's square root: 2 ∫ A(y²) y² 2y dy.
    (0..STEPS)
        .map(|i| {
            let y = (f64::from(i) + 0.5) / f64::from(STEPS);
            let mu = y * y;
            let once = read(table, 1024 * slice, 32, roughness, y);
            4.0 * (1.0 + again(eta, mu, roughness)) * once * y * y * y
        })
        .sum::<f64>()
        / f64::from(STEPS)
}

/// `GGX_COAT_RISE_MEANS`' two means at column `column` of slice `slice` of `table`, `GGX_COAT`: 2 ∫
/// S(mu) mu dmu, then 2 ∫ S(mu) / E(mu) mu dmu, linear between rows in mu's square root.
fn rise_means(table: &[f64], slice: usize, column: usize) -> [f64; 2] {
    const STEPS: u32 = 8192;
    let (eta, roughness) = (ior_of_slice(slice), column as f64 / 31.0);
    let f0 = ((eta - 1.0) / (eta + 1.0)) * ((eta - 1.0) / (eta + 1.0));
    let mut means = [0.0; 2];
    for i in 0..STEPS {
        let y = (f64::from(i) + 0.5) / f64::from(STEPS);
        let albedo = ggx_albedo(y * y, roughness);
        let rise = (read(table, 1024 * slice, 32, roughness, y) - f0 * albedo) / (1.0 - f0);
        let weight = 4.0 * y * y * y / f64::from(STEPS);
        means[0] += weight * rise;
        means[1] += weight * rise / albedo;
    }
    means
}

/// The coat's tables hold their integrals: some of `GGX_COAT`'s entries within 3e-4 of a coarser
/// quadrature, and some of `GGX_COAT_MEAN`'s within 1e-5 of the mean of the albedos `GGX_COAT`
/// gives. `GG_UPDATE_REFERENCES=1` writes both anew, at 512 steps.
#[test]
fn the_coats_tables_hold_their_integrals() {
    if std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1") {
        write_tables();
        return;
    }
    let table: Vec<f64> = GGX_COAT.iter().copied().map(f64::from).collect();
    for (slice, row, column) in [
        (21, 31, 31),
        (21, 1, 6),
        (18, 9, 11),
        (14, 31, 31),
        (14, 0, 0),
        (14, 4, 8),
        (14, 12, 20),
        (13, 2, 3),
        (13, 20, 28),
        (10, 7, 15),
        (6, 1, 30),
        (3, 16, 1),
        (1, 30, 12),
    ] {
        let (eta, roughness) = (ior_of_slice(slice), column as f64 / 31.0);
        let integrated = once(roughness, mu_of_row(row), eta, 256);
        let held = table[1024 * slice + 32 * row + column];
        assert!(
            (held - integrated).abs() < 3e-4,
            "slice {slice}, row {row}, column {column}: {held} held, {integrated} integrated"
        );
    }
    for (slice, column) in [
        (21, 5),
        (14, 0),
        (14, 9),
        (14, 31),
        (13, 17),
        (7, 25),
        (2, 4),
    ] {
        let integrated = mean(&table, slice, column);
        let held = f64::from(GGX_COAT_MEAN[32 * slice + column]);
        assert!(
            (held - integrated).abs() < 1e-5,
            "the mean of slice {slice}, column {column}: {held} held, {integrated} integrated"
        );
        for (which, integrated) in rise_means(&table, slice, column).into_iter().enumerate() {
            let held = f64::from(GGX_COAT_RISE_MEANS[32 * (which * COAT_SLICES + slice) + column]);
            assert!(
                (held - integrated).abs() < 1e-5,
                "rise mean {which} of slice {slice}, column {column}: {held} held, {integrated} \
                 integrated"
            );
        }
    }
}

/// Writes src/ggx_coat.rs's tables of the coat: each slice's albedos at 512 steps, a thread a slice,
/// then their means.
fn write_tables() {
    let slices: Vec<Vec<f64>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..COAT_SLICES)
            .map(|slice| {
                scope.spawn(move || {
                    let eta = ior_of_slice(slice);
                    (0..1024)
                        .map(|i| once((i % 32) as f64 / 31.0, mu_of_row(i / 32), eta, 512))
                        .collect::<Vec<f64>>()
                })
            })
            .collect();
        (threads.into_iter())
            .map(|thread| thread.join().expect("a slice"))
            .collect()
    });
    let table: Vec<f64> = slices.concat();
    let means: Vec<f64> = (0..COAT_SLICES * 32)
        .map(|i| mean(&table, i / 32, i % 32))
        .collect();
    let mut rises = [Vec::new(), Vec::new()];
    for i in 0..COAT_SLICES * 32 {
        let means = rise_means(&table, i / 32, i % 32);
        rises[0].push(means[0]);
        rises[1].push(means[1]);
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/ggx_coat.rs");
    let mut source = std::fs::read_to_string(path).expect("src/ggx_coat.rs");
    source = with_table(&source, "GGX_COAT", &table);
    source = with_table(&source, "GGX_COAT_MEAN", &means);
    source = with_table(&source, "GGX_COAT_RISE_MEANS", &rises.concat());
    std::fs::write(path, source).expect("src/ggx_coat.rs written");
}

/// `source`, a table's file, its table `name` holding `values`.
pub(crate) fn with_table(source: &str, name: &str, values: &[f64]) -> String {
    let mut text = String::new();
    let mut line = String::from("   ");
    for value in values {
        let entry = format!(" {value:.6},");
        if line.len() + entry.len() > 100 {
            text.push_str(&line);
            text.push('\n');
            line = String::from("   ");
        }
        line.push_str(&entry);
    }
    text.push_str(&line);
    text.push('\n');
    let named = source.find(&format!("static {name}: ")).expect("a table");
    let start = named + source[named..].find("= [\n").expect("its start") + 4;
    let end = start + source[start..].find("];").expect("its end");
    [&source[..start], &text, &source[end..]].concat()
}

/// The quadrature against itself, finer, where GGX is narrowest and the view grazes.
#[test]
fn the_coats_quadrature_converges() {
    let (roughness, mu) = (0.25, 0.05);
    let fine = once(roughness, mu, 1.5, 512);
    let coarse = once(roughness, mu, 1.5, 256);
    assert!(
        (fine - coarse).abs() < 1e-4,
        "{coarse} at 256 steps, {fine} at 512"
    );
    // A smooth surface reflects as Fresnel says.
    let smooth = once(0.0, 0.5, 1.5, 16);
    assert!((smooth - fresnel(0.5, 1.5)).abs() < 1e-12, "{smooth}");
}
