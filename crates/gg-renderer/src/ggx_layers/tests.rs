//! The clearcoat's tables against their integrals, which `GG_UPDATE_REFERENCES=1` writes them from
//! (`cargo test --release -p gg-renderer --lib ggx_layers`, about 10 s), and what they're for: layers
//! that add nothing whichever way their normals face, and lose nothing and reflect alike either way
//! where they share one.

use std::f64::consts::{PI, TAU};
use std::sync::LazyLock;

use gg_core::math::{DVec3, libm};

use super::{LAYER_BASE, LAYER_COATS, LAYER_IORS, LAYER_PASSED, LAYER_PASSED_ROWS, LAYER_SPECULAR};
use crate::ggx_coat::tests::{
    again, coat_albedo, fresnel, ior_of_slice, mu_of_row, once, read, with_table,
};

/// The clearcoat's IOR.
const CLEARCOAT_IOR: f64 = 1.5;

/// The least roughness shading takes, where the tables' roughnesses start.
const LEAST_ROUGHNESS: f64 = 0.045;

/// The roughness at `x` along the tables' roughnesses, 0 to 1.
pub(crate) fn roughness_at(x: f64) -> f64 {
    LEAST_ROUGHNESS + (1.0 - LEAST_ROUGHNESS) * x * x
}

/// Where `roughness` is along the tables' roughnesses: clearcoat.slang's `layer_axis`.
pub(crate) fn axis(roughness: f64) -> f64 {
    ((roughness - LEAST_ROUGHNESS) / (1.0 - LEAST_ROUGHNESS))
        .max(0.0)
        .sqrt()
}

/// The clearcoat's albedo for a way at a cosine of `mu`: what clearcoat.slang's
/// `clearcoat_reflected` integrates to, by `steps` by `steps` of quadrature.
fn albedo(mu: f64, roughness: f64, steps: u32) -> f64 {
    (1.0 + again(CLEARCOAT_IOR, mu, roughness)) * once(roughness, mu, CLEARCOAT_IOR, steps)
}

/// The clearcoat's tables in f64: `LAYER_PASSED`, `LAYER_SPECULAR` then `LAYER_BASE`.
static TABLES: LazyLock<[Vec<f64>; 3]> = LazyLock::new(|| {
    [&LAYER_PASSED[..], &LAYER_SPECULAR[..], &LAYER_BASE[..]]
        .map(|table| table.iter().copied().map(f64::from).collect())
});

/// What the clearcoat passes at a cosine of `mu`, 1 less its albedo, from `table`, `LAYER_PASSED`:
/// clearcoat.slang's `clearcoat_passed`.
fn passed(table: &[f64], mu: f64, roughness: f64) -> f64 {
    read(table, 0, LAYER_PASSED_ROWS, axis(roughness), mu.sqrt())
}

/// `LAYER_PASSED`'s entry `i`, by `steps` by `steps` of quadrature.
fn passed_entry(i: usize, steps: u32) -> f64 {
    let y = (i / 32) as f64 / (LAYER_PASSED_ROWS - 1) as f64;
    1.0 - albedo(
        (y * y).max(1e-4),
        roughness_at((i % 32) as f64 / 31.0),
        steps,
    )
}

/// GGX of `roughness` seen at a cosine of `mu`: `take` gets each way it reflects light from, by
/// its cosine to the normal and to the microsurface's normal it reflects off, and that way's share
/// of the light, by the midpoint rule, `steps` by `steps`, over the normals visible from the view,
/// as ggx_coat's `once` integrates them.
pub(crate) fn lobe(roughness: f64, mu: f64, steps: u32, mut take: impl FnMut(f64, f64, f64)) {
    let alpha = roughness * roughness;
    let lambda = |z: f64, xy2: f64| 0.5 * ((1.0 + alpha * alpha * xy2 / (z * z)).sqrt() - 1.0);
    let v = [(1.0 - mu * mu).max(0.0).sqrt(), mu];
    let lambda_v = lambda(v[1], v[0] * v[0]);
    let length = libm::hypot(alpha * v[0], v[1]);
    let stretched = [alpha * v[0] / length, v[1] / length];
    let each = 1.0 / f64::from(steps * steps);
    for i in 0..steps {
        let phi = TAU * (f64::from(i) + 0.5) / f64::from(steps);
        let (sin_phi, cos_phi) = (libm::sin(phi), libm::cos(phi));
        for j in 0..steps {
            let u = (f64::from(j) + 0.5) / f64::from(steps);
            let z = (1.0 - u) * (1.0 + stretched[1]) - stretched[1];
            let sine = (1.0 - z * z).clamp(0.0, 1.0).sqrt();
            let m = [
                alpha * (sine * cos_phi + stretched[0]),
                alpha * sine * sin_phi,
                (z + stretched[1]).max(0.0),
            ];
            let length = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt();
            let m = m.map(|c| c / length);
            let c = v[0] * m[0] + v[1] * m[2];
            let l = [2.0 * c * m[0] - v[0], 2.0 * c * m[1], 2.0 * c * m[2] - v[1]];
            if l[2] > 0.0 {
                let lambda_l = lambda(l[2], l[0] * l[0] + l[1] * l[1]);
                take(
                    l[2],
                    c,
                    each * (1.0 + lambda_v) / (1.0 + lambda_v + lambda_l),
                );
            }
        }
    }
}

/// H over a GGX lobe at each row's cosine, solved by Sinkhorn's scaling: slice `slice` and column
/// `column` of `LAYER_SPECULAR`, the clearcoat passing as `table`, `LAYER_PASSED`, says.
fn solved(table: &[f64], slice: usize, column: usize, steps: u32) -> [f64; 32] {
    let coat_roughness = roughness_at(slice as f64 / (LAYER_COATS - 1) as f64);
    let roughness = roughness_at(column as f64 / 31.0);
    // Each row's lobe as the ways it takes: the row below each, how far it is to the next, and what
    // of the lobe's light passes the clearcoat from there.
    let lobes: Vec<Vec<(usize, f64, f64)>> = (0..32)
        .map(|row| {
            let (mut ways, mut sum) = (Vec::new(), 0.0);
            lobe(roughness, mu_of_row(row), steps, |to_light, _, share| {
                let y = to_light.sqrt() * 31.0;
                let low = (y as usize).min(30);
                let given = share * passed(table, to_light, coat_roughness);
                ways.push((low, y - low as f64, given));
                sum += share;
            });
            for way in &mut ways {
                way.2 /= sum;
            }
            ways
        })
        .collect();
    let mut h = std::array::from_fn(|row| passed(table, mu_of_row(row), coat_roughness).sqrt());
    for _ in 0..100 {
        h = std::array::from_fn(|row| {
            let mean: f64 = (lobes[row].iter())
                .map(|&(low, t, given)| given / (h[low] + (h[low + 1] - h[low]) * t))
                .sum();
            (h[row] * mean).sqrt()
        });
    }
    h
}

/// The mean of the clearcoat's albedo over a dielectric's base: `LAYER_BASE` at IOR `eta`, the
/// clearcoat of `coat_roughness`, passing as `table` says, and the dielectric of `roughness`.
fn base_mean(table: &[f64], eta: f64, coat_roughness: f64, roughness: f64) -> f64 {
    const STEPS: u32 = 4096;
    let (mut taken, mut all) = (0.0, 0.0);
    for i in 0..STEPS {
        let y = (f64::from(i) + 0.5) / f64::from(STEPS);
        let through = y * y * y * (1.0 - coat_albedo(eta, y * y, roughness));
        taken += through * (1.0 - passed(table, y * y, coat_roughness));
        all += through;
    }
    taken / all
}

/// `LAYER_BASE`'s entry `i`.
fn base_entry(table: &[f64], i: usize) -> f64 {
    let (slice, row, column) = (i / (32 * LAYER_COATS), i / 32 % LAYER_COATS, i % 32);
    base_mean(
        table,
        ior_of_slice(3 * slice),
        roughness_at(row as f64 / (LAYER_COATS - 1) as f64),
        roughness_at(column as f64 / 31.0),
    )
}

/// The tables hold their integrals: some of `LAYER_PASSED`'s entries within 2e-4 of a coarser
/// quadrature's, some of `LAYER_SPECULAR`'s columns within 4e-3, and some of `LAYER_BASE`'s entries
/// within 1e-5. `GG_UPDATE_REFERENCES=1` writes them anew.
#[test]
fn the_clearcoats_tables_hold_their_integrals() {
    if std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1") {
        write_tables();
        return;
    }
    let table = &TABLES[0];
    for i in [0, 31, 33, 170, 300, 900, 1500, 2016, 2047] {
        let (held, integrated) = (f64::from(LAYER_PASSED[i]), passed_entry(i, 192));
        assert!(
            (held - integrated).abs() < 2e-4,
            "entry {i} of what passes: {held} held, {integrated} integrated"
        );
    }
    for (slice, column) in [(0, 0), (0, 31), (3, 12), (9, 20), (15, 31)] {
        for (row, h) in solved(table, slice, column, 64).into_iter().enumerate() {
            let held = f64::from(LAYER_SPECULAR[1024 * slice + 32 * row + column]);
            assert!(
                (held - h).abs() < 4e-3,
                "slice {slice}, row {row}, column {column}: {held} held, {h} solved"
            );
        }
    }
    for i in [0, 31, 40, 1000, 2100, 3000, 4095] {
        let (held, integrated) = (f64::from(LAYER_BASE[i]), base_entry(table, i));
        assert!(
            (held - integrated).abs() < 1e-5,
            "the base's entry {i}: {held} held, {integrated} integrated"
        );
    }
}

/// Writes src/ggx_layers.rs's tables: what passes, a thread a row, then what's solved from it, a
/// thread a slice.
fn write_tables() {
    let mut table = vec![0.0; LAYER_PASSED.len()];
    std::thread::scope(|scope| {
        for (row, entries) in table.chunks_mut(32).enumerate() {
            scope.spawn(move || {
                for (column, entry) in entries.iter_mut().enumerate() {
                    *entry = passed_entry(32 * row + column, 512);
                }
            });
        }
    });
    // As shaders read them, from the source's six decimals.
    for entry in &mut table {
        *entry = (*entry * 1e6).round() / 1e6;
    }
    let mut specular = vec![0.0; LAYER_COATS * 1024];
    std::thread::scope(|scope| {
        for (slice, entries) in specular.chunks_mut(1024).enumerate() {
            let table = &table;
            scope.spawn(move || {
                for column in 0..32 {
                    for (row, h) in solved(table, slice, column, 160).into_iter().enumerate() {
                        entries[32 * row + column] = h;
                    }
                }
            });
        }
    });
    let base: Vec<f64> = (0..LAYER_BASE.len())
        .map(|i| base_entry(&table, i))
        .collect();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/ggx_layers.rs");
    let mut source = std::fs::read_to_string(path).expect("src/ggx_layers.rs");
    source = with_table(&source, "LAYER_PASSED", &table);
    source = with_table(&source, "LAYER_SPECULAR", &specular);
    source = with_table(&source, "LAYER_BASE", &base);
    std::fs::write(path, source).expect("src/ggx_layers.rs written");
}

/// `table`'s slices of `rows` rows at `slices`, linear between them, each read at `x` and `y`.
pub(crate) fn sliced(table: &[f64], count: usize, rows: usize, slices: f64, x: f64, y: f64) -> f64 {
    let slice = (slices as usize).min(count - 2);
    let [low, high] = [slice, slice + 1].map(|slice| read(table, slice * rows * 32, rows, x, y));
    low + (high - low) * (slices - slice as f64)
}

/// A clearcoat over a material of `roughness`, as clearcoat.slang layers them, in f64.
#[derive(Clone, Copy)]
struct Layers {
    coat_roughness: f64,
    roughness: f64,
    /// The IOR of the dielectric below.
    eta: f64,
}

impl Layers {
    /// What passes the clearcoat at a cosine of `mu` to its normal.
    fn passed(self, mu: f64) -> f64 {
        passed(&TABLES[0], mu, self.coat_roughness)
    }

    /// `layer_specular`'s H at a cosine of `mu`.
    fn specular(self, mu: f64) -> f64 {
        let slices = axis(self.coat_roughness) * (LAYER_COATS - 1) as f64;
        let (x, y) = (axis(self.roughness), mu.sqrt());
        sliced(&TABLES[1], LAYER_COATS, 32, slices, x, y)
    }

    /// What's left of the base's light by the clearcoat's mean albedo, `layer_base`.
    fn base(self) -> f64 {
        let slices = ((self.eta - 1.0) / (self.eta + 1.0)).sqrt() * 31.0 / 3.0;
        let (x, y) = (axis(self.roughness), axis(self.coat_roughness));
        1.0 - sliced(&TABLES[2], LAYER_IORS, LAYER_COATS, slices, x, y)
    }

    /// What a white metal below reflects of a white sky, seen at a cosine of `mu` to its normal, over
    /// what the clearcoat passes toward the view: 1 where the layers lose nothing.
    fn metal(self, mu: f64) -> f64 {
        let (mut kept, mut all) = (0.0, 0.0);
        lobe(self.roughness, mu, 128, |to_light, _, share| {
            kept += share * self.passed(to_light) / self.specular(to_light);
            all += share;
        });
        kept / all / self.specular(mu)
    }

    /// `metal` of a white dielectric: its own coat, and its base.
    fn dielectric(self, mu: f64) -> f64 {
        let (mut kept, mut all) = (0.0, 0.0);
        lobe(self.roughness, mu, 96, |to_light, off, share| {
            let fresnel = share * fresnel(off, self.eta);
            kept += fresnel * self.passed(to_light) / self.specular(to_light);
            all += fresnel;
        });
        let own = coat_albedo(self.eta, mu, self.roughness);
        const STEPS: u32 = 512;
        let (mut base, mut below) = (0.0, 0.0);
        for i in 0..STEPS {
            let y = (f64::from(i) + 0.5) / f64::from(STEPS);
            let given = y * y * y * (1.0 - coat_albedo(self.eta, y * y, self.roughness));
            base += given * self.passed(y * y);
            below += given;
        }
        own * kept / all / self.specular(mu) + (1.0 - own) * base / below / self.base()
    }
}

/// What a clearcoat over a material that shows `below` of what passes it reflects of a white sky,
/// with what it passes, seen at a cosine of `over` to its own normal, whose albedo there is `albedo`.
fn shown(layers: Layers, albedo: f64, over: f64, below: f64) -> f64 {
    albedo + layers.passed(over) * below
}

/// Roughnesses the clearcoats' tests take, most between the tables' entries: from shading's least up.
pub(crate) const ROUGHNESSES: [f64; 6] = [LEAST_ROUGHNESS, 0.055, 0.12, 0.25, 0.4, 1.0];

/// Cosines of the view to the clearcoat's normal, where it isn't that of the material below, with the
/// clearcoat's albedo of `coat_roughness` at each.
fn parted(coat_roughness: f64) -> [(f64, f64); 5] {
    [0.02, 0.1, 0.3, 0.6, 1.0].map(|over| (over, albedo(over, coat_roughness, 192)))
}

/// A clearcoat over a white metal reflects all of a white sky from each way seen: within 0.3%.
/// Whichever way a normal map turns either's normal, they reflect no more than 0.25% over all of it.
/// Then they lose up to 3%, where a smooth metal is seen at a cosine of 0.02, 0.7% at 0.05 and 0.5%
/// from 0.1 up. What's left is the tables' interpolation. A layering by 1 less the larger of the
/// clearcoat's albedos each way would lose up to 6.7% where the normals agree.
#[test]
fn a_clearcoat_over_a_white_metal_reflects_a_white_sky_whole() {
    for coat_roughness in ROUGHNESSES {
        let parted = parted(coat_roughness);
        for (mu, least) in [
            (0.01, 0.97),
            (0.02, 0.97),
            (0.05, 0.993),
            (0.1, 0.995),
            (0.2, 0.995),
            (0.5, 0.995),
            (1.0, 0.995),
        ] {
            let same = albedo(mu, coat_roughness, 192);
            for roughness in ROUGHNESSES {
                let layers = Layers {
                    coat_roughness,
                    roughness,
                    eta: 1.5,
                };
                let below = layers.metal(mu);
                let shown_same = shown(layers, same, mu, below);
                assert!(
                    (shown_same - 1.0).abs() < 0.003,
                    "coat {coat_roughness} over {roughness}, at {mu}: {shown_same} of the sky"
                );
                for (over, albedo) in parted {
                    let shown = shown(layers, albedo, over, below);
                    assert!(
                        shown > least && shown < 1.0025,
                        "coat {coat_roughness} at {over} over {roughness} at {mu}: {shown}"
                    );
                }
            }
        }
    }
}

/// A clearcoat over a white dielectric, a coat over a Lambertian base, reflects no more than all of
/// a white sky, within 0.2%, whichever way a normal map turns either's normal. It loses up to 1.8%,
/// and 1.1% from head-on to a cosine of 0.2, where they share a normal. Where they don't, it loses up
/// to 9% seen at a cosine of 0.01 to the dielectric's, 5% at 0.05 and 1.5% at 0.2. The dielectric's
/// Fresnel leans its lobe toward grazing, where the clearcoat passes less than `LAYER_SPECULAR` counts
/// on.
#[test]
fn a_clearcoat_over_a_white_dielectric_adds_no_light() {
    for coat_roughness in ROUGHNESSES {
        let parted = parted(coat_roughness);
        for (mu, least_same, least) in [
            (0.01, 0.982, 0.91),
            (0.05, 0.982, 0.95),
            (0.2, 0.989, 0.985),
            (0.6, 0.989, 0.989),
        ] {
            let same = albedo(mu, coat_roughness, 192);
            for roughness in ROUGHNESSES {
                for eta in [1.05, 1.5, 2.4] {
                    let layers = Layers {
                        coat_roughness,
                        roughness,
                        eta,
                    };
                    let below = layers.dielectric(mu);
                    let shown_same = shown(layers, same, mu, below);
                    assert!(
                        shown_same > least_same && shown_same < 1.002,
                        "coat {coat_roughness} over {roughness} of IOR {eta}, at {mu}: {shown_same}"
                    );
                    for (over, albedo) in parted {
                        let shown = shown(layers, albedo, over, below);
                        assert!(
                            shown > least && shown < 1.002,
                            "coat {coat_roughness} at {over} over {roughness} of IOR {eta} at \
                             {mu}: {shown}"
                        );
                    }
                }
            }
        }
    }
}

/// GGX's distribution times Smith's height-correlated visibility, of `roughness`, for unit ways `v`
/// and `l` about +Z, and the cosine Fresnel takes: shading.slang's `ggx_reflected`.
fn ggx_reflected(roughness: f64, v: DVec3, l: DVec3) -> (f64, f64) {
    let alpha = roughness * roughness;
    let alpha2 = alpha * alpha;
    let h = (v + l).normalize();
    let spread = h.x * h.x + h.y * h.y + alpha2 * h.z * h.z;
    let root = |z: f64| (z * z * (1.0 - alpha2) + alpha2).sqrt();
    let visibility = 0.5 / (l.z * root(v.z) + v.z * root(l.z));
    (alpha2 / (PI * spread * spread) * visibility, v.dot(h))
}

/// What a white dielectric under a clearcoat reflects toward `v` of light from `l`, about +Z, per
/// unit of light, as shaders/trace.slang's `reflected_by` sums it. `cycles`: below the clearcoat, 1
/// less its albedo toward the view, as Cycles layers it.
fn reflected(layers: Layers, v: DVec3, l: DVec3, cycles: bool) -> f64 {
    let gloss = |eta: f64, roughness: f64| {
        let (once, off) = ggx_reflected(roughness, v, l);
        (1.0 + again(eta, v.z, roughness)) * fresnel(off, eta) * once
    };
    let through = |mu: f64| 1.0 - coat_albedo(layers.eta, mu, layers.roughness);
    let mean: f64 = {
        const STEPS: u32 = 2048;
        (0..STEPS)
            .map(|i| (f64::from(i) + 0.5) / f64::from(STEPS))
            .map(|y| 4.0 * y * y * y * through(y * y) / f64::from(STEPS))
            .sum()
    };
    let base = through(v.z) * through(l.z) / (PI * mean);
    let own = gloss(layers.eta, layers.roughness);
    let over = gloss(CLEARCOAT_IOR, layers.coat_roughness);
    if cycles {
        return over + layers.passed(v.z) * (own + base);
    }
    let through = layers.passed(v.z) * layers.passed(l.z);
    over + through / (layers.specular(v.z) * layers.specular(l.z)) * own
        + through / layers.base() * base
}

/// A coated dielectric reflects alike either way, light from one way seen from another: within
/// 0.25%, as it does bare, because Multiscatter GGX scales each GGX by its view's cosine. Cycles'
/// layering, held to the same, is off by up to half.
#[test]
fn a_clearcoated_dielectric_reflects_alike_either_way() {
    let at = |mu: f64, phi: f64| {
        let sine = (1.0 - mu * mu).sqrt();
        DVec3::new(sine * libm::cos(phi), sine * libm::sin(phi), mu)
    };
    let mut worst = [0.0_f64; 2];
    for (coat_roughness, roughness, eta) in [(0.05, 0.4, 1.5), (0.3, 0.7, 1.8), (0.6, 0.2, 1.5)] {
        let layers = Layers {
            coat_roughness,
            roughness,
            eta,
        };
        for (v, l) in [
            (at(1.0, 0.0), at(0.05, 0.0)),
            (at(0.7, 0.0), at(0.2, 2.5)),
            (at(0.3, 0.0), at(0.9, 3.1)),
            (at(0.5, 0.0), at(0.45, 3.0)),
        ] {
            for (worst, cycles) in worst.iter_mut().zip([false, true]) {
                let [one, other] = [(v, l), (l, v)].map(|(v, l)| reflected(layers, v, l, cycles));
                *worst = worst.max((one / other - 1.0).abs());
            }
        }
    }
    assert!(worst[0] < 0.0025, "{} apart", worst[0]);
    assert!(worst[1] > 0.3, "Cycles' {} apart", worst[1]);
}
