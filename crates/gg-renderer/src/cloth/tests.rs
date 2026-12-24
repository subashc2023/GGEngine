//! The sheen's table against its integrals, which `GG_UPDATE_REFERENCES=1` writes it from (`cargo
//! test --release -p gg-renderer --lib cloth`), and what it's for: layers that add nothing, lose
//! little and reflect alike either way.

use std::f64::consts::{PI, TAU};
use std::sync::LazyLock;

use gg_core::math::libm;

use super::{SHEEN_BASE, SHEEN_LTC};
use crate::ggx_coat::tests::{coat_albedo, fresnel, ior_of_slice, read, with_table};
use crate::ggx_layers::LAYER_IORS;
use crate::ggx_layers::tests::{ROUGHNESSES, axis, lobe, roughness_at, sliced};

/// The sheen's tables in f64.
static TABLES: LazyLock<[Vec<f64>; 2]> = LazyLock::new(|| {
    [&SHEEN_LTC[..], &SHEEN_BASE[..]].map(|table| table.iter().copied().map(f64::from).collect())
});

/// Sheens' roughnesses the tests take, most between the tables' rows.
const SHEEN_ROUGHNESSES: [f64; 5] = [0.1, 0.25, 0.42, 0.7, 1.0];

/// Cosines to the normal the tests take.
const COSINES: [f64; 6] = [0.02, 0.1, 0.25, 0.5, 0.8, 1.0];

/// A white sheen's albedo at a cosine of `mu`: cloth.slang's `sheen_albedo`.
fn albedo(mu: f64, roughness: f64) -> f64 {
    read(&TABLES[0], 2 * 1024, 32, mu, roughness)
}

/// The share of a white sheen's light, seen at a cosine of `mu`, from each unit of solid angle
/// about `way`, about the normal, the view toward +X: cloth.slang's `sheen_density`.
fn density(mu: f64, roughness: f64, [x, y, z]: [f64; 3]) -> f64 {
    let [a, b] = [0, 1024].map(|first| read(&TABLES[0], first, 32, mu, roughness));
    let (x, y) = (a * x + b * z, a * y);
    let stretched = a / (x * x + y * y + z * z);
    z * stretched * stretched / PI
}

/// The mean of the sheen's albedo over a dielectric's base: `SHEEN_BASE` at IOR `eta`, the
/// dielectric of `roughness`.
fn base_mean(eta: f64, sheen_roughness: f64, roughness: f64) -> f64 {
    const STEPS: u32 = 1024;
    let (mut taken, mut all) = (0.0, 0.0);
    for i in 0..STEPS {
        let y = (f64::from(i) + 0.5) / f64::from(STEPS);
        let through = y * y * y * (1.0 - coat_albedo(eta, y * y, roughness));
        taken += through * albedo(y * y, sheen_roughness);
        all += through;
    }
    taken / all
}

/// `SHEEN_BASE`'s entry `i`.
fn base_entry(i: usize) -> f64 {
    let (slice, row, column) = (i / 1024, i / 32 % 32, i % 32);
    base_mean(
        ior_of_slice(3 * slice),
        row as f64 / 31.0,
        roughness_at(column as f64 / 31.0),
    )
}

/// Some of `SHEEN_BASE`'s entries hold their integrals within 1e-5. `GG_UPDATE_REFERENCES=1` writes
/// it anew.
#[test]
fn the_sheens_table_holds_its_integrals() {
    if std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1") {
        let mut table = vec![0.0; SHEEN_BASE.len()];
        std::thread::scope(|scope| {
            for (slice, entries) in table.chunks_mut(1024).enumerate() {
                scope.spawn(move || {
                    for (i, entry) in entries.iter_mut().enumerate() {
                        *entry = base_entry(1024 * slice + i);
                    }
                });
            }
        });
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/cloth.rs");
        let source = std::fs::read_to_string(path).expect("src/cloth.rs");
        let source = with_table(&source, "SHEEN_BASE", &table);
        std::fs::write(path, source).expect("src/cloth.rs written");
        return;
    }
    for i in [31, 170, 1000, 2500, 3300, 5000, 7100, 8191] {
        let (held, integrated) = (f64::from(SHEEN_BASE[i]), base_entry(i));
        assert!(
            (held - integrated).abs() < 1e-5,
            "entry {i}: {held} held, {integrated} integrated"
        );
    }
}

/// The sheen spreads all it reflects over the ways above its normal, whichever way it's seen from:
/// its density adds to 1 within 0.1%.
#[test]
fn a_sheens_density_adds_to_one() {
    const STEPS: u32 = 1024;
    for roughness in SHEEN_ROUGHNESSES {
        for mu in COSINES {
            if albedo(mu, roughness) < 1e-3 {
                continue;
            }
            let mut sum = 0.0;
            for i in 0..STEPS {
                let phi = TAU * (f64::from(i) + 0.5) / f64::from(STEPS);
                for j in 0..STEPS {
                    // Even in z's square root, near whose 0 smooth sheens' lobes lie.
                    let root = (f64::from(j) + 0.5) / f64::from(STEPS);
                    let z = root * root;
                    let across = (1.0 - z * z).sqrt();
                    let way = [across * libm::cos(phi), across * libm::sin(phi), z];
                    sum += density(mu, roughness, way) * 2.0 * root;
                }
            }
            sum *= TAU / f64::from(STEPS * STEPS);
            assert!((sum - 1.0).abs() < 1e-3, "{sum} at {mu} of {roughness}");
        }
    }
}

/// A sheen over a material, as cloth.slang layers them, in f64.
#[derive(Clone, Copy)]
struct Cloth {
    /// Its color's strongest channel.
    strongest: f64,
    sheen_roughness: f64,
    /// The material's.
    roughness: f64,
    /// The IOR of the dielectric below.
    eta: f64,
}

impl Cloth {
    /// What passes the sheen at a cosine of `mu`.
    fn passed(self, mu: f64) -> f64 {
        1.0 - self.strongest * albedo(mu, self.sheen_roughness)
    }

    /// T of a dielectric's base: cloth.slang's `sheen_through`'s `y`.
    fn base(self, to_view: f64, to_light: f64) -> f64 {
        let slices = ((self.eta - 1.0) / (self.eta + 1.0)).sqrt() * 31.0 / 3.0;
        let mean = sliced(
            &TABLES[1],
            LAYER_IORS,
            32,
            slices,
            axis(self.roughness),
            self.sheen_roughness,
        );
        self.passed(to_view) * self.passed(to_light) / (1.0 - self.strongest * mean)
    }

    /// The mean of T over a GGX lobe of Fresnel `fresnel` seen at a cosine of `mu`.
    fn lobe(self, mu: f64, fresnel: impl Fn(f64) -> f64) -> f64 {
        let (mut kept, mut all) = (0.0, 0.0);
        lobe(self.roughness, mu, 64, |to_light, off, share| {
            let share = share * fresnel(off);
            kept += share * self.passed(mu).min(self.passed(to_light));
            all += share;
        });
        kept / all
    }

    /// What the sheen over a white metal, then over a white dielectric, reflects of a white sky,
    /// its strongest channel's, seen at a cosine of `mu`.
    fn shown(self, mu: f64) -> [f64; 2] {
        let own = self.strongest * albedo(mu, self.sheen_roughness);
        let coat = coat_albedo(self.eta, mu, self.roughness);
        const STEPS: u32 = 512;
        let (mut base, mut below) = (0.0, 0.0);
        for i in 0..STEPS {
            let y = (f64::from(i) + 0.5) / f64::from(STEPS);
            let given = y * y * y * (1.0 - coat_albedo(self.eta, y * y, self.roughness));
            base += given * self.base(mu, y * y);
            below += given;
        }
        let dielectric = coat * self.lobe(mu, |off| fresnel(off, self.eta));
        [
            own + self.lobe(mu, |_| 1.0),
            own + dielectric + (1.0 - coat) * base / below,
        ]
    }
}

/// A sheen over a white material reflects no more than all of a white sky, within 0.1%, seen from
/// any way. Over a dielectric, it loses up to 1.6%, of what the dielectric's own coat reflects.
/// Over a metal, up to 16%, where a white sheen covers a rough one: T is the lesser of what passes
/// each way.
#[test]
fn a_sheen_over_white_adds_no_light() {
    let mut least = [f64::INFINITY; 2];
    for strongest in [0.2, 1.0] {
        for sheen_roughness in SHEEN_ROUGHNESSES {
            for roughness in ROUGHNESSES {
                for eta in [1.05, 1.5, 2.4] {
                    let cloth = Cloth {
                        strongest,
                        sheen_roughness,
                        roughness,
                        eta,
                    };
                    for mu in COSINES {
                        let shown = cloth.shown(mu);
                        for (least, shown) in least.iter_mut().zip(shown) {
                            *least = least.min(shown);
                            assert!(
                                shown < 1.001,
                                "{shown} at {mu}: {strongest}, {sheen_roughness}, {roughness}, {eta}"
                            );
                        }
                    }
                }
            }
        }
    }
    assert!(least[0] > 0.84, "a metal shows {least:?}");
    assert!(least[1] > 0.984, "a dielectric shows {least:?}");
}

/// A white sheen's light from `l` toward `v` and from `v` toward `l` differ, as Zeltner et al.'s
/// fit isn't reciprocal: by the shares of its light in [`WAYS_APART`], over every pair of ways.
#[test]
fn a_sheens_ways_there_and_back_differ_by_its_fit() {
    const STEPS: u32 = 48;
    let middle = |i: u32| (f64::from(i) + 0.5) / f64::from(STEPS);
    for (roughness, most) in SHEEN_ROUGHNESSES.into_iter().zip(WAYS_APART) {
        let (mut apart, mut all) = (0.0, 0.0);
        for (i, j) in (0..STEPS).flat_map(|i| (0..STEPS).map(move |j| (i, j))) {
            let [v, l] = [middle(i), middle(j)];
            for phi in (0..STEPS).map(|k| PI * middle(k)) {
                let flux = |from: f64, to: f64| {
                    let across = (1.0 - to * to).sqrt();
                    let way = [across * libm::cos(phi), across * libm::sin(phi), to];
                    albedo(from, roughness) * density(from, roughness, way) * from
                };
                let [there, back] = [flux(v, l), flux(l, v)];
                apart += (there - back).abs();
                all += there;
            }
        }
        let share = apart / all;
        println!("a sheen of roughness {roughness}: {share:.4} apart");
        assert!(share < most, "{share} apart at {roughness}, {most} allowed");
    }
}

/// How far [`a_sheens_ways_there_and_back_differ_by_its_fit`]'s light may differ, by roughness.
const WAYS_APART: [f64; 5] = [0.55, 0.24, 0.13, 0.055, 0.047];
