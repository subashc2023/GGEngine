//! A dielectric coat over a Lambertian base, simulated in f64: the reference paths traced's coat
//! is held to (shaders/dielectric.slang).
//!
//! The simulation shares no code or tables with the shaders.
//!
//! - Light walks the coat's microsurface as Heitz et al. have it ("Multiple-Scattering Microfacet
//!   BSDFs with the Smith Model", 2016): GGX of uniform heights, its visible normals drawn as Dupuy
//!   and Benyoub's spherical caps draw them ("Sampling Visible GGX Normals with Spherical Caps",
//!   2023). Each scattering reflects or refracts by the dielectric's unpolarized Fresnel. A walk
//!   ends where it leaves the microsurface, above it or below it.
//! - Below the coat, with nothing between, a Lambertian base takes its albedo's share of what
//!   reaches it, and gives that off as a Lambertian surface does, back into the coat.
//!
//! The shaders' coat is checked through a copy of its functions in f64 (`Shaders`), from their own
//! tables. `GG_COAT_WALKS` sets each estimate's walks: 100,000 by default, which the bounds allow
//! for. 20,000,000, in a release build, gives the numbers the bounds' docs quote.

use std::sync::LazyLock;

use gg_core::math::{DVec3, libm};

/// The walks each estimate takes, unless `GG_COAT_WALKS` sets them.
const WALKS: u64 = 100_000;

fn walks() -> u64 {
    std::env::var("GG_COAT_WALKS").map_or(WALKS, |walks| walks.parse().expect("a count"))
}

/// The coat's IOR: glTF's.
const ETA: f64 = 1.5;

/// SplitMix64 (Steele et al., 2014): numbers from 0 to below 1, of 53 bits.
struct Random(u64);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// A way up, cosine-weighted, as a Lambertian surface gives off light.
    fn cosine(&mut self) -> DVec3 {
        let (u, phi) = (self.next(), std::f64::consts::TAU * self.next());
        let r = u.sqrt();
        DVec3::new(
            r * libm::cos(phi),
            r * libm::sin(phi),
            (1.0 - u).max(0.0).sqrt(),
        )
    }
}

/// The share light reflects off a dielectric at a cosine of `c` to the normal, from the side whose
/// IOR is 1 over `eta` of the other's: unpolarized, 1 past total internal reflection.
fn fresnel(c: f64, eta: f64) -> f64 {
    let t2 = 1.0 - (1.0 - c * c) / (eta * eta);
    if t2 <= 0.0 {
        return 1.0;
    }
    let t = t2.sqrt();
    let s = (c - eta * t) / (c + eta * t);
    let p = (eta * c - t) / (eta * c + t);
    0.5 * (s * s + p * p)
}

/// `wi`, toward where light came from, refracted through a facet of normal `m` on its side, into a
/// side of `eta` times its IOR.
fn refract(wi: DVec3, m: DVec3, eta: f64) -> DVec3 {
    let c = wi.dot(m);
    let t = -(1.0 - (1.0 - c * c) / (eta * eta)).max(0.0).sqrt();
    (m * (c / eta + t) - wi / eta).normalize()
}

/// A way at a cosine of `mu` to +Z, up, in the plane of X and Z.
fn way(mu: f64) -> DVec3 {
    DVec3::new((1.0 - mu * mu).max(0.0).sqrt(), 0.0, mu)
}

/// A rough dielectric's microsurface: GGX of `alpha`, between air above and a dielectric of IOR
/// `eta` below.
#[derive(Clone, Copy)]
struct Coat {
    alpha: f64,
    eta: f64,
    /// Whether every facet reflects all: a conductor's walk, by which the walk is checked.
    mirror: bool,
}

/// Where a walk leaves the microsurface.
struct Left {
    /// The way it goes on.
    way: DVec3,
    /// Whether it leaves above, into the air.
    above: bool,
    /// How many times it scattered.
    order: u32,
}

impl Coat {
    fn of(roughness: f64) -> Self {
        Self {
            alpha: roughness * roughness,
            eta: ETA,
            mirror: false,
        }
    }

    /// Smith's Λ toward `w`, of any Z: below the horizon, -1 less Λ toward -`w`.
    fn lambda(self, w: DVec3) -> f64 {
        let tangent2 = (w.x * w.x + w.y * w.y) / (w.z * w.z);
        0.5 * (-1.0 + w.z.signum() * (1.0 + self.alpha * self.alpha * tangent2).sqrt())
    }

    /// A normal visible from `w`, of any Z, from two numbers: Dupuy and Benyoub's caps.
    fn visible_normal(self, w: DVec3, random: &mut Random) -> DVec3 {
        let s = DVec3::new(self.alpha * w.x, self.alpha * w.y, w.z).normalize();
        let phi = std::f64::consts::TAU * random.next();
        let z = (1.0 - random.next()) * (1.0 + s.z) - s.z;
        let sine = (1.0 - z * z).clamp(0.0, 1.0).sqrt();
        let h = DVec3::new(sine * libm::cos(phi), sine * libm::sin(phi), z) + s;
        DVec3::new(self.alpha * h.x, self.alpha * h.y, h.z.max(0.0)).normalize()
    }

    /// The height at which a ray along `w` from height `h` next meets the microsurface, its heights
    /// uniform from -1 to 1, or none where it leaves upward.
    fn next_height(self, w: DVec3, h: f64, u: f64) -> Option<f64> {
        if w.z > 1.0 - 1e-15 {
            return None;
        }
        if w.z.abs() < 1e-15 {
            return Some(h);
        }
        let below = ((h + 1.0) * 0.5).clamp(0.0, 1.0);
        let lambda = self.lambda(w);
        if w.z > 0.0 && u > 1.0 - libm::pow(below, lambda) {
            return None;
        }
        let c = below / libm::pow(1.0 - u, 1.0 / lambda);
        Some((2.0 * c - 1.0).clamp(-1.0, 1.0))
    }

    /// A walk entering the microsurface along `w` from above it or below it.
    fn walk(self, mut w: DVec3, mut above: bool, random: &mut Random) -> Left {
        let mut h = if above { 2.0 } else { -2.0 };
        let mut order = 0;
        loop {
            let u = random.next();
            // Each side sees the microsurface as if from above, its heights and normals turned
            // over.
            let next = if above {
                self.next_height(w, h, u)
            } else {
                self.next_height(-w, -h, u).map(|h| -h)
            };
            let Some(next) = next else {
                return Left {
                    way: w,
                    above,
                    order,
                };
            };
            h = next;
            order += 1;
            assert!(order < 100_000, "a walk that doesn't end");
            let wi = -w;
            let eta = if above { self.eta } else { 1.0 / self.eta };
            let m = if above {
                self.visible_normal(wi, random)
            } else {
                -self.visible_normal(-wi, random)
            };
            let c = wi.dot(m);
            let reflected = self.mirror || random.next() < fresnel(c, eta);
            if reflected {
                w = m * (2.0 * c) - wi;
            } else {
                w = refract(wi, m, eta);
                above = !above;
            }
        }
    }

    /// The share of `walks` walks from above, along `w`, that leave above, and its standard error.
    fn reflected(self, w: impl Fn(&mut Random) -> DVec3, walks: u64, seed: u64) -> (f64, f64) {
        let mut random = Random(seed);
        let reflected = (0..walks)
            .filter(|_| {
                let w = w(&mut random);
                self.walk(w, true, &mut random).above
            })
            .count();
        share(reflected as u64, walks)
    }
}

/// `count` of `of` as a share, and its standard error.
fn share(count: u64, of: u64) -> (f64, f64) {
    let p = count as f64 / of as f64;
    (p, (p * (1.0 - p) / of as f64).sqrt())
}

/// What GGX of `alpha` reflects of light from a way at a cosine of `mu`, scattering once, by
/// Smith's height-correlated masking, times Fresnel of `eta` or of 1: integrated by the midpoint
/// rule, `steps` by `steps`, over the unit square that Heitz maps onto the normals visible from
/// that way ("Sampling the GGX Distribution of Visible Normals", 2018). The walk draws its normals
/// by another map, the caps. Within 2.3e-4 at 256 steps for a mirror of roughness 0.25, and 2e-5
/// of the dielectric.
fn scattered_once(alpha: f64, mu: f64, eta: Option<f64>, steps: u32) -> f64 {
    let coat = Coat {
        alpha,
        eta: ETA,
        mirror: true,
    };
    let v = way(mu);
    let lambda_v = coat.lambda(v);
    // The view stretched to roughness 1, and a basis about it.
    let stretched = DVec3::new(alpha * v.x, alpha * v.y, v.z).normalize();
    let across = DVec3::new(-stretched.y, stretched.x, 0.0);
    let across = if across.length_squared() > 0.0 {
        across.normalize()
    } else {
        DVec3::X
    };
    let up = stretched.cross(across);
    let s = 0.5 * (1.0 + stretched.z);
    let mut sum = 0.0;
    for i in 0..steps {
        let r = ((f64::from(i) + 0.5) / f64::from(steps)).sqrt();
        for j in 0..steps {
            let phi = std::f64::consts::TAU * (f64::from(j) + 0.5) / f64::from(steps);
            let t1 = r * libm::cos(phi);
            let t2 = (1.0 - s) * (1.0 - t1 * t1).max(0.0).sqrt() + s * r * libm::sin(phi);
            let n = across * t1 + up * t2 + stretched * (1.0 - t1 * t1 - t2 * t2).max(0.0).sqrt();
            let m = DVec3::new(alpha * n.x, alpha * n.y, n.z.max(0.0)).normalize();
            let c = v.dot(m);
            let l = m * (2.0 * c) - v;
            if l.z <= 0.0 {
                continue;
            }
            let masking = (1.0 + lambda_v) / (1.0 + lambda_v + coat.lambda(l));
            sum += masking * eta.map_or(1.0, |eta| fresnel(c, eta));
        }
    }
    sum / f64::from(steps * steps)
}

/// The walk scatters once as GGX's single scattering has it: of a mirror and of the dielectric,
/// the share of walks that leave above after scattering once is that integrated (`scattered_once`),
/// within 5 standard errors and 3e-4, the quadrature's own, at roughness 0.25 to 0.9 and from
/// head-on to a cosine of 0.2. A walk of the mirror always leaves above.
#[test]
fn the_coats_walk_scatters_once_as_ggx_does() {
    let walks = walks();
    for roughness in [0.25, 0.5, 0.9] {
        for mirror in [true, false] {
            let coat = Coat {
                mirror,
                ..Coat::of(roughness)
            };
            for mu in [1.0, 0.5, 0.2] {
                let mut random = Random(77);
                let mut once = 0;
                for _ in 0..walks {
                    let left = coat.walk(-way(mu), true, &mut random);
                    assert!(!mirror || left.above, "a mirror's walk leaves below");
                    once += u64::from(left.above && left.order == 1);
                }
                let (p, error) = share(once, walks);
                let eta = (!mirror).then_some(ETA);
                let integrated = scattered_once(coat.alpha, mu, eta, 256);
                assert!(
                    (p - integrated).abs() < 5.0 * error + 3e-4,
                    "roughness {roughness}, {} at a cosine of {mu}: {p} ± {error} once, {integrated} \
                     integrated",
                    if mirror { "mirror" } else { "dielectric" }
                );
            }
        }
    }
}

/// The coat over a Lambertian base sums in closed form, as dielectric.slang's coat takes it.
///
/// - The share of a Lambertian field from below that the coat sends back down is 1 less what it
///   lets through from a white sky above over η²: 1 - (1 - Ē) / η², Ē its mean albedo from above.
/// - What it lets out of that field, by ways out in 8 bands of equal projected solid angle, is in
///   each what it lets through from above that way over π η² ([`band_through`]).
///
/// Both hold where the coat is reciprocal and loses nothing. Then of a base of albedo ρ, the
/// coat's base reflects b (1 - E(wi)) (1 - E(wo)) / (π (1 - Ē)), E the coat's albedo, where b is
/// ρ (1 - Ē) over η² (1 - ρ) + ρ (1 - Ē). So a base of every bounce simulated reflects b (1 - E)
/// of the light from each way, and a white one all.
///
/// At 20,000,000 walks, the first holds within 1.2 of its standard errors (0.00025) at roughness
/// 0.25, 0.5 and 0.9, each band's ratio within 1.0 ± 0.006, and the base's albedo within 1.6.
#[test]
fn the_coat_over_a_lambertian_base_sums_in_closed_form() {
    const BANDS: usize = 8;
    let walks = walks();
    for roughness in [0.25, 0.5, 0.9] {
        let coat = Coat::of(roughness);
        let (mean, mean_error) = coat.reflected(|random| -random.cosine(), walks, 1);
        // From below, a Lambertian field.
        let mut random = Random(2);
        let (mut back, mut bands) = (0, [0u64; BANDS]);
        for _ in 0..walks {
            let left = coat.walk(random.cosine(), false, &mut random);
            if left.above {
                bands[band_of(left.way.z, BANDS)] += 1;
            } else {
                back += 1;
            }
        }
        let (back, back_error) = share(back, walks);
        let closed = 1.0 - (1.0 - mean) / (ETA * ETA);
        let error = libm::hypot(back_error, mean_error / (ETA * ETA));
        assert!(
            (back - closed).abs() < 5.0 * error,
            "roughness {roughness}: {back} sent back, {closed} by 1 - (1 - Ē) / η²"
        );
        for (band, &count) in bands.iter().enumerate() {
            let (out, out_error) = share(count, walks);
            let (through, through_error) = band_through(coat, band, BANDS, walks, 3 + band as u64);
            // What leaves in the band, over its projected solid angle, π / BANDS, is what comes
            // through from above over π η².
            let ratio = ETA * ETA * out * BANDS as f64 / through;
            let error = ratio * libm::hypot(out_error / out, through_error / through);
            assert!(
                (ratio - 1.0).abs() < 5.0 * error,
                "roughness {roughness}, band {band}: η² N P / T = {ratio} ± {error}"
            );
        }
        for rho in [0.5, 1.0] {
            let b = rho * (1.0 - mean) / (ETA * ETA * (1.0 - rho) + rho * (1.0 - mean));
            for mu in [1.0, 0.5, 0.2] {
                let mut random = Random(11);
                let (mut coated, mut based) = (0, 0);
                for _ in 0..walks {
                    match walk_coated(coat, rho, -way(mu), &mut random) {
                        Some(true) => based += 1,
                        Some(false) => coated += 1,
                        None => {}
                    }
                }
                let (albedo, _) = share(coated, walks);
                let (base, error) = share(based, walks);
                assert!(
                    (base - b * (1.0 - albedo)).abs() < 5.0 * error + 1e-12,
                    "roughness {roughness}, ρ {rho} (b {b}), from a cosine of {mu}: the base gives \
                     {base} ± {error}, b (1 - E) {}",
                    b * (1.0 - albedo)
                );
                if rho == 1.0 {
                    assert_eq!(coated + based, walks, "a white base loses light");
                }
            }
        }
    }
}

/// The band of `bands`, of equal projected solid angle, a way of Z `z` lies in.
fn band_of(z: f64, bands: usize) -> usize {
    ((z * z * bands as f64) as usize).min(bands - 1)
}

/// What `coat` lets through of light from above in `band` of `bands`, cosine-weighted within it,
/// and its standard error, by `walks` / `bands` walks.
fn band_through(coat: Coat, band: usize, bands: usize, walks: u64, seed: u64) -> (f64, f64) {
    let walks = walks / bands as u64;
    let (reflected, error) = coat.reflected(
        |random| {
            let z2 = (band as f64 + random.next()) / bands as f64;
            let phi = std::f64::consts::TAU * random.next();
            let s = (1.0 - z2).max(0.0).sqrt();
            -DVec3::new(s * libm::cos(phi), s * libm::sin(phi), z2.sqrt())
        },
        walks,
        seed,
    );
    (1.0 - reflected, error)
}

/// Where light entering `coat` along `w`, over a Lambertian base of albedo `rho`, leaves: whether
/// it left after reaching the base, or none where the base took it.
fn walk_coated(coat: Coat, rho: f64, w: DVec3, random: &mut Random) -> Option<bool> {
    if coat.walk(w, true, random).above {
        return Some(false);
    }
    loop {
        if random.next() >= rho {
            return None;
        }
        if coat.walk(random.cosine(), false, random).above {
            return Some(true);
        }
    }
}

/// The shaders' coat, copied in f64 from dielectric.slang and trace.slang, of glTF's dielectric of
/// specular factor 1, from the tables they read.
struct Shaders;

/// Cycles' tables of GGX's albedo (shaders/ggx_albedo.slang), and the coat's (src/ggx_coat.rs).
static TABLES: LazyLock<[Vec<f64>; 4]> = LazyLock::new(|| {
    let parse = |source: &str, name: &str, open: &str, close: &str| -> Vec<f64> {
        let table = &source[source.find(name).expect("the table")..];
        let entries = &table[table.find(open).expect("its entries") + open.len()..];
        let entries = &entries[..entries.find(close).expect("their end")];
        (entries.split(','))
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| entry.parse().expect("an entry"))
            .collect()
    };
    let slang = include_str!("../shaders/ggx_albedo.slang");
    let coat = include_str!("../src/ggx_coat.rs");
    [
        parse(slang, "GGX_E[", "{", "}"),
        parse(slang, "GGX_E_AVG[", "{", "}"),
        parse(coat, "GGX_COAT:", "= [", "];"),
        parse(coat, "GGX_COAT_MEAN:", "= [", "];"),
    ]
});

/// `table`'s `rows` rows of 32 entries from `first`, at `x` across and `y` down, 0 to 1 each,
/// linear between its entries.
fn read(table: &[f64], first: usize, rows: usize, x: f64, y: f64) -> f64 {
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

impl Shaders {
    /// dielectric.slang's `dielectric_again` at a cosine of `mu`, of `roughness`.
    fn again(mu: f64, roughness: f64) -> f64 {
        let albedo = read(&TABLES[0], 0, 32, roughness, mu.clamp(0.0, 1.0).sqrt());
        let mean = read(&TABLES[1], 0, 1, roughness, 0.0);
        let f0 = 0.04;
        let real = (ETA - 1.0) / (4.08567 + 1.00071 * ETA);
        let fresnel = f0 + (1.0 - f0) * ((real - f0) / (1.0 - f0)).clamp(0.0, 1.0);
        let tinted = fresnel * mean / (1.0 - fresnel * (1.0 - mean));
        tinted * ((1.0 - albedo) / albedo)
    }

    /// The coat's slice of z for IOR 1.5, and the fraction of the way to the next.
    fn slice() -> (usize, f64) {
        let z = ((ETA - 1.0) / (ETA + 1.0)).sqrt() * 31.0;
        (z as usize, z - (z as usize) as f64)
    }

    /// dielectric.slang's `coat_albedo` at a cosine of `mu`, of `roughness`.
    fn albedo(mu: f64, roughness: f64) -> f64 {
        let (slice, t) = Self::slice();
        let y = mu.clamp(0.0, 1.0).sqrt();
        let [low, high] =
            [slice, slice + 1].map(|slice| read(&TABLES[2], 1024 * slice, 32, roughness, y));
        (1.0 + Self::again(mu, roughness)) * (low + (high - low) * t)
    }

    /// dielectric.slang's `coat_mean`, of `roughness`.
    fn mean(roughness: f64) -> f64 {
        let (slice, t) = Self::slice();
        let [low, high] =
            [slice, slice + 1].map(|slice| read(&TABLES[3], 32 * slice, 1, roughness, 0.0));
        low + (high - low) * t
    }

    /// What the coat of `roughness` reflects of light from `l` toward `v`, times the cosine, by
    /// shading.slang's `brdf`: GGX of the dielectric's Fresnel, scaled by 1 more than `again` at
    /// `v`.
    fn coat(v: DVec3, l: DVec3, roughness: f64) -> f64 {
        if v.z <= 0.0 || l.z <= 0.0 {
            return 0.0;
        }
        let alpha2 = libm::pow(roughness, 4.0);
        let h = (v + l).normalize();
        let spread = h.z * h.z * (alpha2 - 1.0) + 1.0;
        let distribution = alpha2 / (std::f64::consts::PI * spread * spread);
        let visibility = 0.5
            / (l.z * (v.z * v.z * (1.0 - alpha2) + alpha2).sqrt()
                + v.z * (l.z * l.z * (1.0 - alpha2) + alpha2).sqrt());
        let f = fresnel(v.dot(h).max(0.0), ETA);
        (1.0 + Self::again(v.z, roughness)) * distribution * visibility * f * l.z
    }

    /// What the coat's base of color `b` reflects of light from `l` toward `v`, times the cosine.
    fn base(v: DVec3, l: DVec3, roughness: f64, b: f64) -> f64 {
        let through = |w: DVec3| 1.0 - Self::albedo(w.z, roughness);
        b * through(v) * through(l) / (std::f64::consts::PI * (1.0 - Self::mean(roughness))) * l.z
    }
}

/// `reflected` of each way in about +Z, integrated: the midpoint rule over rings by the cosine,
/// finer toward the horizon, each of 512 segments.
fn integrated(reflected: impl Fn(DVec3) -> f64) -> f64 {
    const RINGS: u32 = 1024;
    const SEGMENTS: u32 = 512;
    let mut sum = 0.0;
    for ring in 0..RINGS {
        // The cosine is s², by which rings crowd toward the horizon, where the coat grows fast.
        let s = (f64::from(ring) + 0.5) / f64::from(RINGS);
        let (cos, weight) = (s * s, 2.0 * s / f64::from(RINGS));
        let sin = (1.0 - cos * cos).sqrt();
        for segment in 0..SEGMENTS {
            let phi = std::f64::consts::TAU * (f64::from(segment) + 0.5) / f64::from(SEGMENTS);
            let l = DVec3::new(sin * libm::cos(phi), sin * libm::sin(phi), cos);
            sum += reflected(l) * weight * std::f64::consts::TAU / f64::from(SEGMENTS);
        }
    }
    sum
}

/// `reflected` of each way about unit `center`, integrated: the midpoint rule over rings by the
/// cosine to it, finer toward it, where GGX's lobe peaks, each of 512 segments. Ways below the
/// horizon add nothing.
fn integrated_about(center: DVec3, reflected: impl Fn(DVec3) -> f64) -> f64 {
    const RINGS: u32 = 1024;
    const SEGMENTS: u32 = 512;
    let (t, b) = center.any_orthonormal_pair();
    let mut sum = 0.0;
    for ring in 0..RINGS {
        let s = (f64::from(ring) + 0.5) / f64::from(RINGS);
        let (cos, weight) = (1.0 - 2.0 * s * s, 4.0 * s / f64::from(RINGS));
        let sin = (1.0 - cos * cos).max(0.0).sqrt();
        for segment in 0..SEGMENTS {
            let phi = std::f64::consts::TAU * (f64::from(segment) + 0.5) / f64::from(SEGMENTS);
            let w = center * cos + t * (sin * libm::cos(phi)) + b * (sin * libm::sin(phi));
            if w.z > 0.0 {
                sum += reflected(w) * weight * std::f64::consts::TAU / f64::from(SEGMENTS);
            }
        }
    }
    sum
}

/// The shaders' coat against the walk.
///
/// - Its albedo, Cycles' Multiscatter GGX's, lies under the walk's: by up to 0.031 at roughness
///   0.25 seen at a cosine of 0.05, and up to 10% of the walk's head-on at roughness 0.9 and 1, at
///   20,000,000 walks. It's held within those, by roughness, from each of 7 ways.
/// - Its base reflects within 0.2% of its closed form of the coat's own albedo, so its error is
///   the coat's: from each way, of a white base, it's 1 - A where the walk's is 1 - E.
#[test]
fn the_shaders_coat_departs_from_the_walk_by_its_albedo() {
    let walks = walks();
    // By roughness, the most the shaders' albedo may lie under the walk's.
    for (roughness, under) in [(0.25, 0.035), (0.5, 0.012), (0.9, 0.013), (1.0, 0.014)] {
        let coat = Coat::of(roughness);
        for mu in [1.0, 0.7, 0.5, 0.3, 0.2, 0.1, 0.05] {
            let (walked, error) = coat.reflected(|_| -way(mu), walks, 21);
            let shaded = Shaders::albedo(mu, roughness);
            assert!(
                shaded - walked < 5.0 * error && walked - shaded < under + 5.0 * error,
                "roughness {roughness}, at a cosine of {mu}: {shaded} shaded, {walked} ± {error} \
                 walked"
            );
        }
    }
}

/// The shaders' coat reflects all of a white sky from each way seen, as the closed form does: the
/// coat and its white base together, within 0.05%, at roughness 0.25, 0.5 and 0.9, from head-on to
/// a cosine of 0.05. What's left is the tables' interpolation, most at roughness 0.25 seen at a
/// cosine of 0.2. From the light's side, the coat is Cycles' Multiscatter GGX, which scales GGX by
/// the view's cosine: within 0.25%. Its base is reciprocal.
#[test]
fn the_shaders_coat_reflects_a_white_sky_whole() {
    for roughness in [0.25, 0.5, 0.9] {
        for mu in [1.0, 0.5, 0.2, 0.05] {
            let fixed = way(mu);
            let mirror = DVec3::new(-fixed.x, 0.0, fixed.z);
            let seen = integrated_about(mirror, |l| Shaders::coat(fixed, l, roughness))
                + integrated(|l| Shaders::base(fixed, l, roughness, 1.0));
            assert!(
                (seen - 1.0).abs() < 6e-4,
                "roughness {roughness}, seen at a cosine of {mu}: {seen} of a white sky"
            );
            // Each way seen of the light from `fixed`: the BRDF, times the cosine seen.
            let lit = integrated_about(mirror, |v| Shaders::coat(v, fixed, roughness) * v.z)
                / fixed.z
                + integrated(|v| Shaders::base(v, fixed, roughness, 1.0) * v.z) / fixed.z;
            assert!(
                (lit - 1.0).abs() < 2.5e-3,
                "roughness {roughness}, lit at a cosine of {mu}: {lit} of a white sky"
            );
            let other = way(0.4);
            let there = Shaders::base(fixed, other, roughness, 1.0) / other.z;
            let back = Shaders::base(other, fixed, roughness, 1.0) / fixed.z;
            assert!(
                (there / back - 1.0).abs() < 1e-12,
                "{there} there, {back} back"
            );
        }
    }
}
