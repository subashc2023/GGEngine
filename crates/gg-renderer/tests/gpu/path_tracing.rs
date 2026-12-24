//! GPU tests for path-traced BRDFs, sky sampling, bumps, masks, micromaps, emitters, and walked hierarchies.

use std::collections::HashSet;
use std::f32::consts::FRAC_1_SQRT_2;
use std::f32::consts::FRAC_PI_2;
use std::f32::consts::FRAC_PI_4;
use std::f32::consts::PI;
use std::f64::consts::FRAC_1_SQRT_2 as FRAC_1_SQRT_2_F64;
use std::path::Path;
use std::sync::atomic::Ordering;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_gpu::harness;
use gg_gpu::{BUFFER_SHRINK_WINDOW, ColorSpace};
use gg_renderer::{
    AlphaMode, AmbientOcclusion, Antialiasing, Atmosphere, Draws, Hdr, Map, Material, MeshDraw,
    Mipmaps, ModelMesh, ModelVertex, Outline, PixelPick, Projection, Reflections, RenderData,
    RenderLight, RenderLightKind, Renderer, Sampled, Settings, SkinVertex, SkyImage,
    TRACED_BOUNCES, Texels, Textures, Tracing, ViewMode, Viewpoint, Workflow, Wrap, codes,
};

use crate::cycles::Finish;
use crate::support::*;

/// Path-traced ground shades as its BRDF says, within 2% each channel.
///
/// Open ground in four strips is seen at 45 degrees: Lambertian (a dielectric of specular factor
/// 0), half metal of roughness 0.5, colored metal of roughness 1, and a colored dielectric of
/// roughness 0.8 and specular factor 0.5. It's traced under a sky of one color, then under only the
/// sun. The reference is the paths' BRDF ([`traced_reflected`]): its dielectric a coat over a
/// Lambertian base, and its metal, each GGX scaled as Cycles' Multiscatter GGX scales it.
/// It's integrated over the sky in f64 ([`traced_albedo`]), and taken times the cosine toward the
/// sun. So it fails on GGX sampled or weighed wrongly against the sky's own sampling, on the lobes'
/// chances, and on the specular factor's IOR.
///
/// First, the albedo tables the multiple scattering reads hold GGX's: at the metals' roughness seen
/// at 45 degrees, its albedo integrated in f64 within 0.2%, and the mean albedo their own albedo's
/// mean over the hemisphere within 0.2%.
pub(crate) fn path_traced_ground_shades_as_its_brdf() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 32;
    let grounds = [
        Ground {
            base: Vec3::splat(0.8),
            metallic: 0.0,
            roughness: 1.0,
            specular: 0.0,
        },
        Ground {
            base: Vec3::splat(0.8),
            metallic: 0.5,
            roughness: 0.5,
            specular: 1.0,
        },
        ROUGH_METAL,
        Ground {
            base: Vec3::new(0.2, 0.5, 0.8),
            metallic: 0.0,
            roughness: 0.8,
            specular: 0.5,
        },
    ];
    let strips = grounds.len() as u32;
    let (up, seen) = (DVec3::Y, SEEN_AT_45.normalize());
    for roughness in [0.5, 1.0] {
        let integrated = albedo_of(up, |l| {
            ggx_once(up, seen, l, roughness).map_or(0.0, |(ggx, _)| ggx)
        });
        let tabled = ggx_albedo(up.dot(seen), roughness);
        assert!(
            (tabled / integrated - 1.0).abs() < 0.002,
            "GGX's albedo at roughness {roughness}: {tabled} in the table, {integrated} integrated"
        );
        // Its mean over the ways in, cosine-weighted: 2 times the integral of E(mu) mu.
        const STEPS: u32 = 4096;
        let mean = (0..STEPS)
            .map(|i| {
                let mu = (f64::from(i) + 0.5) / f64::from(STEPS);
                2.0 * mu * ggx_albedo(mu, roughness)
            })
            .sum::<f64>()
            / f64::from(STEPS);
        let tabled = ggx_mean_albedo(roughness);
        assert!(
            (tabled / mean - 1.0).abs() < 0.002,
            "GGX's mean albedo at roughness {roughness}: {tabled} in the table, {mean} by E"
        );
    }
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let mut draws = Draws::default();
    for (i, ground) in grounds.iter().enumerate() {
        let material = Material {
            base_color: ground.base.extend(1.0),
            workflow: metallic(ground.metallic, ground.roughness),
            specular: ground.specular,
            ..Material::default()
        };
        let material = stores.materials.add(&material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let strip = Mat4::from_translation(Vec3::new(4.0 * i as f32 - 6.0, 0.0, 0.0))
            * Mat4::from_rotation_x(-FRAC_PI_2)
            * Mat4::from_scale(Vec3::new(4.0, 8.0, 1.0));
        draws.push_draw(strip, &draw, 0);
    }
    // Down at 45 degrees, orthographic, so every point of a strip is seen at one angle.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 10.0, 10.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_4),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    const SKY: f32 = 0.5;
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    const SUN: f32 = 2.0;
    let mut check = |stores: &mut Stores, what: &str, expected: &dyn Fn(Ground) -> Vec3| {
        settle(&mut renderer, stores, viewport, viewpoint, &draws);
        let frame = traced(&mut renderer, stores, viewport, viewpoint, &draws, 64);
        for (i, ground) in grounds.iter().enumerate() {
            let center = [WIDTH / strips * i as u32 + WIDTH / strips / 2, HEIGHT / 2];
            let mean = linear_mean(&frame, WIDTH, center, 5);
            let expected = expected(*ground);
            let off = (mean / expected - 1.0).abs().max_element();
            assert!(
                off < 0.02,
                "{what}, strip {i}: {mean} against {expected}, {off:.3} off"
            );
        }
    };
    check(&mut stores, "the sky", &|ground| {
        (traced_albedo(ground, up, seen) * f64::from(SKY)).as_vec3()
    });
    stores.sky = None;
    stores.lights = vec![RenderLight {
        color: Vec3::splat(SUN),
        ..sun(-ROUGH_METAL_SUN, None)
    }];
    let toward_sun = ROUGH_METAL_SUN.as_dvec3().normalize();
    check(&mut stores, "the sun", &|ground| {
        (traced_reflected(ground, up, seen, toward_sun) * f64::from(SUN)).as_vec3()
    });
}

/// A ground's material, as glTF's metallic-roughness has it, with KHR_materials_specular's factor.
#[derive(Clone, Copy)]
pub(crate) struct Ground {
    pub(crate) base: Vec3,
    pub(crate) metallic: f32,
    pub(crate) roughness: f32,
    pub(crate) specular: f32,
}

/// [`path_traced_ground_shades_as_its_brdf`]'s colored metal of roughness 1.
const ROUGH_METAL: Ground = Ground {
    base: Vec3::new(0.9, 0.8, 0.6),
    metallic: 1.0,
    roughness: 1.0,
    specular: 1.0,
};

/// The way a sun lights [`ROUGH_METAL`] from, across the view's way, 63 degrees up.
const ROUGH_METAL_SUN: Vec3 = Vec3::new(-0.5, 1.0, 0.0);

/// The way toward a view down at 45 degrees from +Z, as the ground tests see it, unnormalized.
const SEEN_AT_45: DVec3 = DVec3::new(0.0, 1.0, 1.0);

/// GGX's single scattering of light from unit `l` toward unit `v` about unit normal `n`, of
/// `roughness`, times the cosine, per unit of Fresnel, as shading.slang's `ggx_specular` has it: its
/// distribution times Smith's height-correlated visibility. With it, v.h, the cosine Fresnel takes.
/// None where either way is below the horizon.
fn ggx_once(n: DVec3, v: DVec3, l: DVec3, roughness: f64) -> Option<(f64, f64)> {
    let (n_dot_l, n_dot_v) = (n.dot(l), n.dot(v));
    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return None;
    }
    let alpha2 = math::libm::pow(roughness, 4.0);
    let h = (v + l).normalize();
    let spread = n.dot(h) * n.dot(h) * (alpha2 - 1.0) + 1.0;
    let distribution = alpha2 / (std::f64::consts::PI * spread * spread);
    let visibility = 0.5
        / (n_dot_l * (n_dot_v * n_dot_v * (1.0 - alpha2) + alpha2).sqrt()
            + n_dot_v * (n_dot_l * n_dot_l * (1.0 - alpha2) + alpha2).sqrt());
    Some((distribution * visibility * n_dot_l, v.dot(h).max(0.0)))
}

/// `reflected`, a function of the way in, integrated over the ways in about unit normal `n`: by the
/// midpoint rule in their cosine and their angle round `n`. For roughness 0.5 and up, within 0.01%.
fn albedo_of<T>(n: DVec3, reflected: impl Fn(DVec3) -> T) -> T
where
    T: Default + std::ops::Add<Output = T> + std::ops::Mul<f64, Output = T>,
{
    const RINGS: u32 = 512;
    const SEGMENTS: u32 = 1024;
    let (t, b) = n.any_orthonormal_pair();
    let mut sum = T::default();
    for ring in 0..RINGS {
        let cos = (f64::from(ring) + 0.5) / f64::from(RINGS);
        let sin = (1.0 - cos * cos).sqrt();
        for segment in 0..SEGMENTS {
            let phi = std::f64::consts::TAU * (f64::from(segment) + 0.5) / f64::from(SEGMENTS);
            let l = t * (sin * math::libm::cos(phi)) + b * (sin * math::libm::sin(phi)) + n * cos;
            sum = sum + reflected(l);
        }
    }
    sum * (std::f64::consts::TAU / f64::from(RINGS * SEGMENTS))
}

/// What paths traced reflect of light from unit `l` toward unit `v`, times the cosine, on `ground`
/// of unit normal `n`, as shading.slang's `brdf` has it.
///
/// - GGX, of its metal's Schlick Fresnel scaled by 1 more than [`scattered_again`], and of its
///   dielectric's own ([`Dielectric`]) scaled by 1 more than [`Dielectric::again`].
/// - The coat's Lambertian base: the base color times what the coat lets through toward `v` and
///   from `l`, 1 less its albedo each way ([`Dielectric::coat_albedo`]), over π times 1 less its
///   mean albedo ([`Dielectric::coat_mean`]).
pub(crate) fn traced_reflected(ground: Ground, n: DVec3, v: DVec3, l: DVec3) -> DVec3 {
    let roughness = f64::from(ground.roughness);
    let Some((ggx, v_dot_h)) = ggx_once(n, v, l, roughness) else {
        return DVec3::ZERO;
    };
    let (base, metallic) = (ground.base.as_dvec3(), f64::from(ground.metallic));
    let mu = n.dot(v);
    let again = if metallic > 0.0 {
        scattered_again(base, mu, roughness) * metallic
    } else {
        DVec3::ZERO
    };
    let schlick = base + (DVec3::ONE - base) * math::libm::pow(1.0 - v_dot_h, 5.0);
    let dielectric = Dielectric::of(f64::from(ground.specular));
    let weight = if dielectric.eta == 1.0 {
        0.0
    } else {
        (1.0 - metallic) * (1.0 + dielectric.again(mu, roughness))
    };
    let through = |mu: f64| 1.0 - dielectric.coat_albedo(mu, roughness);
    let coat = through(mu) * through(n.dot(l)) / (1.0 - dielectric.coat_mean(roughness));
    let fresnel = schlick * (DVec3::splat(metallic) + again)
        + DVec3::splat(weight * dielectric.fresnel(v_dot_h));
    let diffuse = base * ((1.0 - metallic) * coat * n.dot(l) / std::f64::consts::PI);
    diffuse + fresnel * ggx
}

/// What `ground` of unit normal `n` reflects toward unit `v` of a sky of one light, as a share, by
/// paths traced: [`traced_reflected`] integrated over the ways in ([`albedo_of`]).
fn traced_albedo(ground: Ground, n: DVec3, v: DVec3) -> DVec3 {
    albedo_of(n, |l| traced_reflected(ground, n, v, l))
}

/// A metallic-roughness material's dielectric, as shaders/dielectric.slang's `Dielectric` takes
/// it: its IOR, what it reflects head-on, and what a dielectric of its IOR reflects head-on.
#[derive(Clone, Copy)]
struct Dielectric {
    eta: f64,
    f0: f64,
    f0_real: f64,
}

impl Dielectric {
    /// The dielectric of specular factor `factor`, as dielectric.slang's `dielectric_of` makes it:
    /// IOR 1.5 and F0 0.04, then F0 times the factor and that F0's IOR, unless the factor is 1.
    fn of(factor: f64) -> Self {
        let f0_of = |ior: f64| ((ior - 1.0) / (ior + 1.0)) * ((ior - 1.0) / (ior + 1.0));
        let (mut f0, mut eta) = (f0_of(1.5), 1.5);
        let level = (0.5 * factor).max(0.0);
        if level != 0.5 {
            f0 *= 2.0 * level;
            let root = f0.clamp(0.0, 0.99).sqrt();
            eta = (1.0 + root) / (1.0 - root);
        }
        Self {
            eta,
            f0: f0.clamp(0.0, 1.0),
            f0_real: f0_of(eta),
        }
    }

    /// Its Fresnel at a cosine of `c` to the microsurface's normal: dielectric.slang's
    /// `dielectric_fresnel`, the dielectric's own ([`fresnel_dielectric`]) remapped onto F0 to 1.
    fn fresnel(self, c: f64) -> f64 {
        let real = fresnel_dielectric(c, self.eta);
        let s = ((real - self.f0_real) / (1.0 - self.f0_real)).clamp(0.0, 1.0);
        self.f0 + (1.0 - self.f0) * s
    }

    /// What its GGX scatters past its first scattering, over what it scatters once, seen at a
    /// cosine of `mu`, of `roughness`: dielectric.slang's `dielectric_again`.
    fn again(self, mu: f64, roughness: f64) -> f64 {
        let albedo = ggx_albedo(mu, roughness);
        let mean = ggx_mean_albedo(roughness);
        let real = (self.eta - 1.0) / (4.08567 + 1.00071 * self.eta);
        let s = ((real - self.f0_real) / (1.0 - self.f0_real)).clamp(0.0, 1.0);
        let fresnel = self.f0 + (1.0 - self.f0) * s;
        let tinted = fresnel * mean / (1.0 - fresnel * (1.0 - mean));
        tinted * ((1.0 - albedo) / albedo)
    }

    /// What its coat of `roughness` reflects of light from a way at a cosine of `mu`: GGX's single
    /// scattering from src/ggx_coat.rs's `GGX_COAT`, scaled by 1 more than [`Dielectric::again`],
    /// as dielectric.slang's `coat_albedo` reads it. 0 where it reflects nothing.
    fn coat_albedo(self, mu: f64, roughness: f64) -> f64 {
        if self.eta == 1.0 {
            return 0.0;
        }
        let (slice, t) = coat_slice(self.eta);
        let y = mu.clamp(0.0, 1.0).sqrt();
        let [low, high] = [slice, (slice + 1).min(COAT_SLICES - 1)]
            .map(|slice| coat_table(&COAT_TABLES[0], 1024 * slice, 32, roughness, y));
        (1.0 + self.again(mu, roughness)) * (low + (high - low) * t)
    }

    /// Its coat's mean albedo, cosine-weighted, as dielectric.slang's `coat_mean` reads
    /// src/ggx_coat.rs's `GGX_COAT_MEAN`. 0 where it reflects nothing.
    fn coat_mean(self, roughness: f64) -> f64 {
        if self.eta == 1.0 {
            return 0.0;
        }
        let (slice, t) = coat_slice(self.eta);
        let [low, high] = [slice, (slice + 1).min(COAT_SLICES - 1)]
            .map(|slice| coat_table(&COAT_TABLES[1], 32 * slice, 1, roughness, 0.0));
        low + (high - low) * t
    }
}

/// The coat's slices of z: src/ggx_coat.rs's `COAT_SLICES`.
const COAT_SLICES: usize = 22;

/// The coat's slice of z for IOR `eta`, kept to the last: the slice below, and the fraction of the
/// way to the next, as dielectric.slang's `coat_slice` has them.
fn coat_slice(eta: f64) -> (usize, f64) {
    let z = (((eta - 1.0) / (eta + 1.0)).abs().sqrt() * 31.0).min((COAT_SLICES - 1) as f64);
    let slice = (z as usize).min(COAT_SLICES - 1);
    (slice, z - slice as f64)
}

/// The coat's tables, `GGX_COAT` and `GGX_COAT_MEAN`, as src/ggx_coat.rs holds them.
static COAT_TABLES: std::sync::LazyLock<[Vec<f64>; 2]> = std::sync::LazyLock::new(|| {
    let source = include_str!("../../src/ggx_coat.rs");
    ["GGX_COAT:", "GGX_COAT_MEAN:"].map(|name| {
        let table = &source[source.find(name).expect("the table")..];
        let entries = &table[table.find("= [").expect("its entries") + 3..];
        let entries = &entries[..entries.find("];").expect("their end")];
        (entries.split(','))
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| entry.parse().expect("an entry"))
            .collect()
    })
});

/// `table`'s `rows` rows of 32 entries from `first`, at `x` across and `y` down, 0 to 1 each,
/// linear between its entries, as dielectric.slang's `read_table` reads it.
fn coat_table(table: &[f64], first: usize, rows: usize, x: f64, y: f64) -> f64 {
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

/// The share of light a dielectric of relative IOR `eta` reflects at a cosine of `c` to the
/// normal, unpolarized: dielectric.slang's `fresnel_dielectric`, Cycles'.
pub(crate) fn fresnel_dielectric(c: f64, eta: f64) -> f64 {
    let eta_cos_t_sq = eta * eta - (1.0 - c * c);
    if eta_cos_t_sq <= 0.0 {
        return 1.0;
    }
    let c = c.abs();
    let cos_t = -eta_cos_t_sq.sqrt() / eta;
    let r_s = (c + eta * cos_t) / (c - eta * cos_t);
    let r_p = (cos_t + eta * c) / (eta * c - cos_t);
    0.5 * (r_s * r_s + r_p * r_p)
}

/// What a thin wall of glass of IOR `ior` lets through at a cosine of `c` to its normal, of color
/// `color` crossed head-on: dielectric.slang's `slab`, Cycles' thin glass.
pub(crate) fn slab_passes(c: f64, ior: f64, color: DVec3) -> DVec3 {
    let fresnel = fresnel_dielectric(c, ior);
    let inside = (1.0 - (1.0 - c * c) / (ior * ior)).sqrt();
    let crossed = color.powf(1.0 / inside);
    let kept = crossed * fresnel;
    crossed * (1.0 - fresnel) * (1.0 - fresnel) / (DVec3::ONE - kept * kept)
}

/// What a thin wall of glass of IOR `ior` reflects at a cosine of `c` to its normal, of color
/// `color` crossed head-on: dielectric.slang's `slab`, Cycles' thin glass.
pub(crate) fn slab_reflects(c: f64, ior: f64, color: DVec3) -> DVec3 {
    let fresnel = fresnel_dielectric(c, ior);
    let inside = (1.0 - (1.0 - c * c) / (ior * ior)).sqrt();
    let crossed = color.powf(1.0 / inside);
    let kept = crossed * fresnel;
    fresnel + slab_passes(c, ior, color) * kept
}

/// What a metal of head-on color `f0` scatters past its first scattering, over what it scatters
/// once, seen at a cosine of `mu`, of `roughness`: ggx_albedo.slang's `scattered_again`, Cycles'
/// Multiscatter GGX.
fn scattered_again(f0: DVec3, mu: f64, roughness: f64) -> DVec3 {
    let albedo = ggx_albedo(mu, roughness);
    let mean = ggx_mean_albedo(roughness);
    let fresnel = f0 + (DVec3::ONE - f0) / 21.0;
    let tinted = fresnel * mean / (DVec3::ONE - fresnel * (1.0 - mean));
    tinted * ((1.0 - albedo) / albedo)
}

/// Cycles' tables of GGX's albedo, `GGX_E` and `GGX_E_AVG`, as src/ggx_coat.rs holds them.
static GGX_TABLES: std::sync::LazyLock<[Vec<f64>; 2]> = std::sync::LazyLock::new(|| {
    let source = include_str!("../../src/ggx_coat.rs");
    ["GGX_E:", "GGX_E_AVG:"].map(|name| {
        let table = &source[source.find(name).expect("the table")..];
        let entries = &table[table.find("= [").expect("its entries") + 3..];
        let entries = &entries[..entries.find("];").expect("their end")];
        (entries.split(','))
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| entry.parse().expect("an entry"))
            .collect()
    })
});

/// GGX's albedo at a cosine of `mu` and `roughness`, as ggx_albedo.slang's `ggx_albedo` reads it.
fn ggx_albedo(mu: f64, roughness: f64) -> f64 {
    let table = &GGX_TABLES[0];
    assert_eq!(table.len(), 1024, "GGX_E's entries");
    let y = mu.clamp(0.0, 1.0).sqrt() * 31.0;
    let x = roughness.clamp(0.0, 1.0) * 31.0;
    let (row, column) = ((y as usize).min(31), (x as usize).min(31));
    let at = |row: usize, column: usize| table[32 * row.min(31) + column.min(31)];
    let across = x - column as f64;
    let low = at(row, column) + (at(row, column + 1) - at(row, column)) * across;
    let high = at(row + 1, column) + (at(row + 1, column + 1) - at(row + 1, column)) * across;
    low + (high - low) * (y - row as f64)
}

/// GGX's mean albedo at `roughness`, as ggx_albedo.slang's `ggx_mean_albedo` reads it.
fn ggx_mean_albedo(roughness: f64) -> f64 {
    let table = &GGX_TABLES[1];
    assert_eq!(table.len(), 32, "GGX_E_AVG's entries");
    let x = roughness.clamp(0.0, 1.0) * 31.0;
    let i = (x as usize).min(31);
    table[i] + (table[(i + 1).min(31)] - table[i]) * (x - i as f64)
}

/// Path-traced sky light is drawn toward a bright patch of sky, as its light says.
///
/// [`ROUGH_METAL`] is under a sky of 0.5 above the horizon and black below: first even, then 40 times as bright within 3 degrees of
/// [`ROUGH_METAL_SUN`], then of that way mirrored across the view's plane. The patch is too dim
/// beside the sky round it to be cut out as a sun.
///
/// - Its mean light is the sky's by the ground's albedo, plus the patch's light past the sky's by
///   the BRDF toward its middle, within 2% each channel.
/// - Paths draw ways toward the sky by its light, weighed against their bounces'. So its pixels'
///   luminance strays from their mean by under [`EVEN_SKY_STRAY`] of it under the even sky, and
///   [`PATCHED_SKY_STRAY`] under the patch.
/// - The patch comes after frames that don't trace, then moves while frames trace. Either way, the
///   ways are drawn by the sky's new light.
pub(crate) fn path_traced_sky_light_is_drawn_toward_a_bright_patch() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let metal = Material {
        base_color: Vec4::new(0.9, 0.8, 0.6, 1.0),
        workflow: metallic(1.0, 1.0),
        ..Material::default()
    };
    let metal = stores.materials.add(&metal);
    let floor = MeshDraw::with_material(square, metal, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 10.0, 10.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_4),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    const SKY_SIZE: [u32; 2] = [512, 256];
    const SKY: f32 = 0.5;
    const PATCH: f32 = 40.0 * SKY;
    let seen = SEEN_AT_45.normalize();
    let albedo = traced_albedo(ROUGH_METAL, DVec3::Y, seen).as_vec3();
    let [width, height] = SKY_SIZE.map(|side| side as f32);
    // A texel's way, as an image sky maps it: center column toward +X, top row straight up.
    let way = |x: u32, y: u32| {
        let round = ((x as f32 + 0.5) / width - 0.5) * 2.0 * PI;
        let down = (y as f32 + 0.5) / height * PI;
        let (sine, cosine) = (math::libm::sinf(down), math::libm::cosf(down));
        Vec3::new(
            sine * math::libm::cosf(round),
            cosine,
            sine * math::libm::sinf(round),
        )
    };
    let reach = math::libm::cosf(3.0 * PI / 180.0);
    let in_patch = |x: u32, y: u32, toward: Vec3| way(x, y).dot(toward.normalize()) >= reach;
    // The sky's pixels, with the patch toward `toward`, if any.
    let pixels = |toward: Option<Vec3>| {
        sky_pixels(SKY_SIZE, |x, y| {
            if toward.is_some_and(|toward| in_patch(x, y, toward)) {
                [PATCH; 3]
            } else if y < SKY_SIZE[1] / 2 {
                [SKY; 3]
            } else {
                [0.0; 3]
            }
        })
    };
    // The ground's mean light under the patch toward `toward`: the patch's light past the sky's, by
    // each texel's solid angle, is its illuminance facing it.
    let patched = |toward: Vec3| {
        let mut illuminance = 0.0;
        for y in 0..SKY_SIZE[1] {
            let [top, bottom] = [y, y + 1].map(|row| math::libm::cosf(row as f32 / height * PI));
            let solid = 2.0 * PI / width * (top - bottom);
            let texels = (0..SKY_SIZE[0]).filter(|&x| in_patch(x, y, toward)).count();
            illuminance += (PATCH - SKY) * solid * texels as f32;
        }
        let reflected =
            traced_reflected(ROUGH_METAL, DVec3::Y, seen, toward.as_dvec3().normalize());
        albedo * SKY + reflected.as_vec3() * illuminance
    };
    // Checks the ground's mean light against `expected`, and that its pixels' luminance strays from
    // their mean by under `most` of it.
    let check =
        |renderer: &mut Renderer, stores: &mut Stores, what: &str, expected: Vec3, most: f32| {
            let frame = traced(renderer, stores, viewport, viewpoint, &draws, 64);
            let mean = linear_mean(&frame, SIZE, [SIZE / 2, SIZE / 2], 8);
            let off = (mean / expected - 1.0).abs().max_element();
            assert!(
                off < 0.02,
                "{what}, the ground shows {mean} against {expected}, {off:.3} off"
            );
            let lights: Vec<f32> = (0..SIZE * SIZE)
                .map(|i| linear_mean(&frame, SIZE, [i % SIZE, i / SIZE], 0))
                .map(luminance)
                .collect();
            let mean = lights.iter().sum::<f32>() / lights.len() as f32;
            let variance = lights
                .iter()
                .map(|light| (light - mean) * (light - mean))
                .sum::<f32>()
                / lights.len() as f32;
            let stray = variance.sqrt() / mean;
            assert!(
                stray < most,
                "{what}, the ground's pixels stray by {stray:.3} of their mean"
            );
        };
    let sky = (stores.textures)
        .add("sky", SKY_SIZE, pixels(None), Texels::Hdr)
        .expect("a sky");
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let even = albedo * SKY;
    let what = "under the even sky";
    check(&mut renderer, &mut stores, what, even, EVEN_SKY_STRAY);
    let replace = |stores: &mut Stores, toward: Vec3| {
        (stores.textures)
            .replace("sky", sky, SKY_SIZE, pixels(Some(toward)), Texels::Hdr)
            .expect("a sky");
    };
    replace(&mut stores, ROUGH_METAL_SUN);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The frame after the patch streams shows it, and prefilters it. So only tracing starting over
    // makes the sky's distribution anew.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let expected = patched(ROUGH_METAL_SUN);
    let what = "under the patch";
    check(
        &mut renderer,
        &mut stores,
        what,
        expected,
        PATCHED_SKY_STRAY,
    );
    // The patch moves across the view's plane, where the BRDF toward it is the same. Frames go on
    // tracing while it streams, so only its prefiltering makes the sky's distribution anew.
    let mirrored = ROUGH_METAL_SUN * Vec3::new(-1.0, 1.0, 1.0);
    replace(&mut stores, mirrored);
    for _ in 0..200 {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(64),
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if renderer.streaming().is_empty() {
            break;
        }
    }
    assert!(
        renderer.streaming().is_empty(),
        "the moved patch still streams after 200 frames"
    );
    let expected = patched(mirrored);
    let what = "under the moved patch";
    check(
        &mut renderer,
        &mut stores,
        what,
        expected,
        PATCHED_SKY_STRAY,
    );
}

/// How far [`path_traced_sky_light_is_drawn_toward_a_bright_patch`]'s pixels may stray from their
/// mean under the even sky, as a share of it: 0.055 as traced, 0.124 with no ways drawn toward the
/// sky, where the bounces that would leave below the ground's horizon end.
const EVEN_SKY_STRAY: f32 = 0.07;

/// And under the patch: 0.058 as traced, and 0.058 moved; 0.31 with no ways drawn toward the sky,
/// and 0.20 moved with the ways still drawn toward where it was.
const PATCHED_SKY_STRAY: f32 = 0.12;

/// Path-traced sunlight on a rough gray plane matches the raster's within [`SUNLIGHT_ERROR`].
///
/// Only the sun lights the plane. With no sky, the plane sees nothing else. With no shadows, the
/// raster's light is its BRDF times the sun's, and the paths' BRDF is the raster's, shading.slang's
/// `brdf`.
pub(crate) fn path_traced_sunlight_matches_the_rasters() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let gray = Material {
        base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    };
    let gray = stores.materials.add(&gray);
    let floor = MeshDraw::with_material(square, gray, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    stores.lights = vec![RenderLight {
        color: Vec3::splat(2.0),
        ..sun(Vec3::new(0.3, -1.0, 0.2), None)
    }];
    // Down at the floor, from the side: the specular highlight changes across it.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 3.0, 4.0),
        rotation: Quat::from_rotation_x(-0.6),
        projection: Projection::Perspective {
            fov: PI / 4.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = frame_pixels(&mut renderer);
    let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 16);
    for center in [[16, 40], [32, 32], [48, 24]] {
        let [raster, traced] = [&raster, &traced].map(|frame| linear_mean(frame, SIZE, center, 6));
        let off = (traced / raster - 1.0).abs().max_element();
        assert!(
            off < SUNLIGHT_ERROR,
            "at {center:?}, traced {traced} and raster {raster}: {off:.4} off"
        );
    }
}

/// How far [`path_traced_sunlight_matches_the_rasters`]'s raster may stray from the paths, as a
/// share of their light.
///
/// The raster is within 0.06% at each place.
const SUNLIGHT_ERROR: f32 = 0.005;

/// Two black renders give a relative error of 0/0. They must fail the comparison too.
fn misses(error: f32, bound: f32) -> bool {
    !error.is_finite() || error.abs() >= bound
}

/// The raster's sky light matches the path tracer's.
///
/// Open ground lies under a graded image sky, in strips of roughness 0 to 1, seen from above at 45
/// degrees. Near strips are metal and far ones a gray dielectric. Only the sky lights the ground.
/// So the raster's split sum and its irradiance stand against paths that sample the sky itself.
/// Each strip's mean light is within [`SKY_LIGHT_ERROR`] of the paths' at 256 a pixel, a metal's
/// within [`METAL_SKY_LIGHT_ERROR`]. Both shade by shading.slang's `brdf`, the raster the sky's
/// light by the split sum. The mirror's paths divide GGX's peak by its own, where an f32 can lose
/// it (`ggx_spread`). Both lights are read back as floats: a strip is one color, so 8 bits a channel
/// would round its raster by up to half a step, 0.55%, each GPU its own way.
pub(crate) fn the_rasters_sky_light_matches_paths_traced() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 80;
    const STRIPS: u32 = 5;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(graded_sky(&mut stores.textures));
    let mut draws = Draws::default();
    let roughness = |i: u32| i as f32 / (STRIPS - 1) as f32;
    for (row, z) in [(0, 1.5), (1, -1.5)] {
        for i in 0..STRIPS {
            let material = Material {
                base_color: if row == 0 {
                    Vec4::new(0.9, 0.8, 0.6, 1.0)
                } else {
                    Vec4::new(0.5, 0.5, 0.5, 1.0)
                },
                workflow: metallic(if row == 0 { 1.0 } else { 0.0 }, roughness(i)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
            let at = Vec3::new(2.0 * i as f32 - 4.0, 0.0, z);
            let strip = Mat4::from_translation(at)
                * Mat4::from_rotation_x(-FRAC_PI_2)
                * Mat4::from_scale(Vec3::new(2.0, 3.0, 1.0));
            draws.push_draw(strip, &draw, 0);
        }
    }
    // Down at 45 degrees, orthographic, so every point of a strip is seen at one angle.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 10.0, 10.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_4),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    renderer.read_light(true);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = light_read(&renderer);
    let view = (viewport, viewpoint, &draws);
    let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
    let mut missed = Vec::new();
    for (row, y) in [("metal", HEIGHT * 3 / 4), ("dielectric", HEIGHT / 4)] {
        for i in 0..STRIPS {
            // Over 31 by 31 of the strip's pixels, 5 in from its sides, which all see alike: the
            // paths' mean strays from their light by about 0.15% on the roughest metal.
            let center = [WIDTH / STRIPS * i + WIDTH / STRIPS / 2, y];
            let [raster, traced] =
                [&raster, &traced].map(|light| light_mean(light, WIDTH, center, 15));
            let off = luminance(raster) / luminance(traced) - 1.0;
            let bound = if row == "metal" {
                METAL_SKY_LIGHT_ERROR[i as usize]
            } else {
                SKY_LIGHT_ERROR
            };
            if misses(off, bound) {
                missed.push(format!(
                    "{row} at roughness {:.2}: {:+.1}%",
                    roughness(i),
                    100.0 * off
                ));
            }
        }
    }
    assert!(
        missed.is_empty(),
        "the raster's sky light misses by: {}",
        missed.join("; ")
    );
}

/// The sky-light tests' sky: a blue zenith to a pale horizon, brighter toward -X, over dark ground.
/// It's 512 texels across, so its specular light has an atmosphere's five levels of roughness.
pub(crate) fn graded_sky(textures: &mut Textures) -> SkyImage {
    let texture = sky_texture(textures, GRADED_SKY, graded);
    SkyImage {
        texture,
        luminance: 1.0,
        rotation: 0.0,
    }
}

/// [`graded_sky`]'s texels across and down.
const GRADED_SKY: [u32; 2] = [512, 256];

/// [`graded_sky`]'s texel `x`, `y`.
fn graded(x: u32, y: u32) -> [f32; 3] {
    let [width, height] = GRADED_SKY;
    // How far up, from -1 straight down to 1 straight up, and round, from 0 at -X.
    let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
    let round = (x as f32 + 0.5) / width as f32;
    if up > 0.0 {
        let pale = 1.0 - up;
        // Brighter toward -X, so the lobes' reach round the sky shows.
        let bright = 1.0 + 0.5 * math::libm::cosf(2.0 * PI * round);
        [
            (0.2 + 0.5 * pale) * bright,
            (0.35 + 0.4 * pale) * bright,
            0.8 * bright,
        ]
    } else {
        [0.12, 0.09, 0.06]
    }
}

/// [`graded_sky`] with two narrow bright windows, 4 degrees across and from 2 to 25 degrees up, 15
/// degrees either side of -Z. Each is about 8 times the sky round it: no sun, which would be 100
/// times.
fn windowed_sky(textures: &mut Textures) -> SkyImage {
    let [width, height] = GRADED_SKY;
    let texture = sky_texture(textures, GRADED_SKY, |x, y| {
        let up = 90.0 * (1.0 - 2.0 * (y as f32 + 0.5) / height as f32);
        // Degrees round from -Z, a quarter of the way across, toward +X.
        let round = 360.0 * ((x as f32 + 0.5) / width as f32 - 0.25);
        let window = [-15.0_f32, 15.0].iter().any(|at| (round - at).abs() < 2.0);
        if window && (2.0..25.0).contains(&up) {
            [6.0, 5.6, 5.0]
        } else {
            graded(x, y)
        }
    });
    SkyImage {
        texture,
        luminance: 1.0,
        rotation: 0.0,
    }
}

/// The raster's sky light matches the paths' near grazing.
///
/// [`the_rasters_sky_light_matches_paths_traced`]'s strips are seen at a cosine of 0.2, then of
/// 0.04, long, so the view sees nothing past them: metal, then the gray dielectric. There the sky's
/// diffuse gives way most to its specular, and the split sum's lookup misses a glancing view's lobe
/// most (shading.slang's `split_sum_light`). Each strip's mean light is within
/// [`GRAZING_SKY_LIGHT_ERROR`] of the paths' at 256 a pixel.
pub(crate) fn the_rasters_sky_light_matches_paths_traced_at_grazing() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 80;
    const STRIPS: u32 = 5;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(graded_sky(&mut stores.textures));
    let roughness = |i: u32| i as f32 / (STRIPS - 1) as f32;
    let viewport = filling([WIDTH, HEIGHT]);
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (row, (named, base_color, metal)) in [
        ("metal", Vec4::new(0.9, 0.8, 0.6, 1.0), 1.0),
        ("dielectric", Vec4::new(0.5, 0.5, 0.5, 1.0), 0.0),
    ]
    .into_iter()
    .enumerate()
    {
        let mut draws = Draws::default();
        for i in 0..STRIPS {
            let material = Material {
                base_color,
                workflow: metallic(metal, roughness(i)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
            let strip = Mat4::from_translation(Vec3::new(2.0 * i as f32 - 4.0, 0.0, 0.0))
                * Mat4::from_rotation_x(-FRAC_PI_2)
                * Mat4::from_scale(Vec3::new(2.0, 40.0, 1.0));
            draws.push_draw(strip, &draw, 0);
        }
        for (at, cosine) in [(0, 0.2), (1, 0.04)] {
            // Orthographic, so every point of a strip is seen at one angle, and 20 of its 40 long.
            let down = math::libm::asin(cosine);
            let viewpoint = Viewpoint {
                position: DVec3::new(0.0, 14.0 * cosine, 14.0 * math::libm::cos(down)),
                rotation: Quat::from_rotation_x(-down as f32),
                projection: Projection::Orthographic {
                    height: 20.0 * cosine as f32,
                    near: 1.0,
                    far: 30.0,
                },
            };
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
            let raster = light_read(&renderer);
            let view = (viewport, viewpoint, &draws);
            let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
            for i in 0..STRIPS {
                let center = [WIDTH / STRIPS * i + WIDTH / STRIPS / 2, HEIGHT / 2];
                let [raster, traced] =
                    [&raster, &traced].map(|light| light_mean(light, WIDTH, center, 5));
                let off = luminance(raster) / luminance(traced) - 1.0;
                let line = format!(
                    "{named} at a cosine of {cosine:.2}, roughness {:.2}: {:+.1}%",
                    roughness(i),
                    100.0 * off
                );
                if misses(off, GRAZING_SKY_LIGHT_ERROR[row][at][i as usize]) {
                    missed.push(line.clone());
                }
                found.push(line);
            }
        }
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "the raster's sky light at grazing misses by: {}",
        missed.join("; ")
    );
}

/// The raster's reflections of a hazy horizon match paths traced.
///
/// Long gold ceilings of the roughnesses [`HAZY_ROUGHNESS`] are seen from below at a cosine of
/// 0.05, so each reflects the ground just below the horizon. [`hazy_sky`]'s ground glows toward the
/// horizon, so the split sum's ground must be looked up near it (shading.slang's
/// `split_sum_light`), not straight down. Each ceiling's mean light is within [`HAZY_SKY_ERROR`] of
/// 256 paths a pixel.
pub(crate) fn the_rasters_sky_reflections_of_a_hazy_horizon_match_paths_traced() {
    const WIDTH: u32 = 120;
    const HEIGHT: u32 = 80;
    let strips = HAZY_ROUGHNESS.len() as u32;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(hazy_sky(&mut stores.textures));
    let mut draws = Draws::default();
    for (i, &roughness) in HAZY_ROUGHNESS.iter().enumerate() {
        let material = Material {
            base_color: Vec4::new(0.9, 0.8, 0.6, 1.0),
            workflow: metallic(1.0, roughness),
            ..Material::default()
        };
        let material = stores.materials.add(&material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        // Facing down, and long, so the middle of the view sees nothing past it.
        let strip = Mat4::from_translation(Vec3::new(2.0 * i as f32 - 2.0, 0.0, 0.0))
            * Mat4::from_rotation_x(FRAC_PI_2)
            * Mat4::from_scale(Vec3::new(2.0, 40.0, 1.0));
        draws.push_draw(strip, &draw, 0);
    }
    // Orthographic, so every point of a ceiling is seen at one angle.
    let up = math::libm::asin(0.05);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, -14.0 * 0.05, 14.0 * math::libm::cos(up)),
        rotation: Quat::from_rotation_x(up as f32),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    renderer.read_light(true);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = light_read(&renderer);
    let view = (viewport, viewpoint, &draws);
    let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (i, &roughness) in HAZY_ROUGHNESS.iter().enumerate() {
        let center = [WIDTH / strips * i as u32 + WIDTH / strips / 2, HEIGHT / 2];
        let [raster, traced] = [&raster, &traced].map(|light| light_mean(light, WIDTH, center, 5));
        let off = luminance(raster) / luminance(traced) - 1.0;
        let line = format!("roughness {roughness:.2}: {:+.1}%", 100.0 * off);
        if misses(off, HAZY_SKY_ERROR[i]) {
            missed.push(line.clone());
        }
        found.push(line);
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "the raster's reflections of a hazy horizon miss by: {}",
        missed.join("; ")
    );
}

/// [`the_rasters_sky_reflections_of_a_hazy_horizon_match_paths_traced`]'s ceilings' roughnesses.
const HAZY_ROUGHNESS: [f32; 3] = [0.05, 0.1, 0.15];

/// How far [`the_rasters_sky_reflections_of_a_hazy_horizon_match_paths_traced`]'s ceilings may
/// stray, by [`HAZY_ROUGHNESS`].
///
/// The raster is within 4.1%. With its ground looked up straight down, it was 19% and 41% dark at
/// roughness 0.1 and 0.15. Weighed by the cube's own lobe, the split sum was 8.6% and 22% bright.
const HAZY_SKY_ERROR: [f32; 3] = [0.05, 0.06, 0.065];

/// [`graded_sky`] over a ground that glows toward the horizon, as haze does: 5 times as bright at
/// the horizon as straight down, by e less each 11 degrees lower.
fn hazy_sky(textures: &mut Textures) -> SkyImage {
    let [_, height] = GRADED_SKY;
    let texture = sky_texture(textures, GRADED_SKY, |x, y| {
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        if up > 0.0 {
            graded(x, y)
        } else {
            let glow = 1.0 + 4.0 * math::libm::expf(8.0 * up);
            [0.12 * glow, 0.09 * glow, 0.06 * glow]
        }
    });
    SkyImage {
        texture,
        luminance: 1.0,
        rotation: 0.0,
    }
}

/// [`the_rasters_sky_light_matches_paths_traced_at_grazing`]'s bounds: the metal's, then the
/// dielectric's; at a cosine of 0.2, then of 0.04; by roughness.
///
/// - At 0.2, the metal is 3.9% over at roughness 0.5, and 5.3% and 4.7% under at 0.75 and 1, as
///   docs/DEFECTS.md keeps. The dielectric is within 1%. Weighed by the cube's own lobe, the split
///   sum was 12% under at 0.5 and 0.75 on metal, and 4% on the dielectric.
/// - At 0.04, the metal is within 0.7% and the dielectric 2.8%. Weighed by the cube's own lobe,
///   the split sum was 20% to 25% under on metal, and 8% to 15% on the dielectric.
const GRAZING_SKY_LIGHT_ERROR: [[[f32; 5]; 2]; 2] = [
    [
        [0.025, 0.03, 0.05, 0.07, 0.06],
        [0.02, 0.02, 0.02, 0.02, 0.02],
    ],
    [
        [0.01, 0.01, 0.01, 0.015, 0.015],
        [0.04, 0.03, 0.03, 0.035, 0.035],
    ],
];

/// How far the raster's sky light on a dielectric may stray from the paths', as a share of their
/// luminance.
///
/// The raster is within 1.3% at each roughness.
const SKY_LIGHT_ERROR: f32 = 0.015;

/// How far [`the_rasters_sky_light_matches_paths_traced`]'s metal strips may stray, by roughness.
///
/// Roughness 0.75 misses by 2.3% and 1 by 1.7% of the light the paths' BRDF integrates to over the
/// sky in f64, which the paths match within 0.1% at 4,096 a pixel; at the test's 256, 2.4% and
/// 1.8%. That's the split sum's lookup alone, as docs/DEFECTS.md keeps, since both scale a metal's
/// GGX alike for what it scatters more than once. Weighed by the cube's own lobe, 0.75 missed by
/// 4.8%.
const METAL_SKY_LIGHT_ERROR: [f32; 5] = [0.01, 0.01, 0.025, 0.04, 0.02];

/// The raster's sky light under TAA matches paths traced, at 45 degrees and near grazing.
///
/// Under TAA, what's opaque takes the sky's specular light by taps along its own lobe, turned each
/// frame (shading.slang's `sky_lobe`). Long strips of metal of F0 (0.9, 0.8, 0.6), then of a gray
/// dielectric, of roughness 0 to 1, lie under [`graded_sky`], seen at a cosine of 0.71 and then
/// of 0.2. Once TAA settles, each strip's mean light is within [`TAA_SKY_LIGHT_ERROR`] of 256 paths
/// a pixel. The split sum's is up to 5.3% off there (docs/DEFECTS.md).
pub(crate) fn the_rasters_sky_light_under_taa_matches_paths_traced() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 80;
    const STRIPS: u32 = 5;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(graded_sky(&mut stores.textures));
    let roughness = |i: u32| i as f32 / (STRIPS - 1) as f32;
    let viewport = filling([WIDTH, HEIGHT]);
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (row, base_color, metal) in [
        ("metal", Vec4::new(0.9, 0.8, 0.6, 1.0), 1.0),
        ("dielectric", Vec4::new(0.5, 0.5, 0.5, 1.0), 0.0),
    ] {
        let mut draws = Draws::default();
        for i in 0..STRIPS {
            let material = Material {
                base_color,
                workflow: metallic(metal, roughness(i)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
            // Long, so the view sees nothing past it.
            let strip = Mat4::from_translation(Vec3::new(2.0 * i as f32 - 4.0, 0.0, 0.0))
                * Mat4::from_rotation_x(-FRAC_PI_2)
                * Mat4::from_scale(Vec3::new(2.0, 40.0, 1.0));
            draws.push_draw(strip, &draw, 0);
        }
        for (at, cosine) in [(0, FRAC_1_SQRT_2_F64), (1, 0.2)] {
            // Orthographic, so every point of a strip is seen at one angle.
            let down = math::libm::asin(cosine);
            let viewpoint = Viewpoint {
                position: DVec3::new(0.0, 14.0 * cosine, 14.0 * math::libm::cos(down)),
                rotation: Quat::from_rotation_x(-down as f32),
                projection: Projection::Orthographic {
                    height: 4.0,
                    near: 1.0,
                    far: 30.0,
                },
            };
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            for _ in 0..TAA_SETTLES {
                let data = RenderData {
                    antialiasing: Antialiasing::Taa,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            let raster = light_read(&renderer);
            let view = (viewport, viewpoint, &draws);
            let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
            for i in 0..STRIPS {
                let center = [WIDTH / STRIPS * i + WIDTH / STRIPS / 2, HEIGHT / 2];
                let [raster, traced] =
                    [&raster, &traced].map(|light| light_mean(light, WIDTH, center, 5));
                let off = luminance(raster) / luminance(traced) - 1.0;
                let line = format!(
                    "{row} at a cosine of {cosine:.2}, roughness {:.2}: {:+.1}%",
                    roughness(i),
                    100.0 * off
                );
                if misses(off, TAA_SKY_LIGHT_ERROR[at][i as usize]) {
                    missed.push(line.clone());
                }
                found.push(line);
            }
        }
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "the raster's sky light under TAA misses by: {}",
        missed.join("; ")
    );
}

/// The frames TAA settles over in the sky-light tests: at a still pixel's share of 0.04 a frame,
/// what's left of its first frames is a ten-thousandth.
const TAA_SETTLES: u32 = 224;

/// How far [`the_rasters_sky_light_under_taa_matches_paths_traced`]'s strips may stray, at a
/// cosine of 0.71 and then of 0.2, by roughness.
///
/// The dielectric is within 0.9% at each. The metal is within 0.7%, but 2% dark at roughness 0.75
/// seen at a cosine of 0.2.
const TAA_SKY_LIGHT_ERROR: [[f32; 5]; 2] = [
    [0.01, 0.01, 0.01, 0.01, 0.015],
    [0.01, 0.01, 0.02, 0.025, 0.015],
];

/// A bright window's reflection in a glossy floor under TAA streaks as the paths' does.
///
/// [`windowed_sky`]'s windows lie 15 degrees either side of the view, which looks down 12 degrees
/// over a dark gray floor, of roughness 0.25 on the left and 0.5 on the right. Once TAA settles,
/// each streak's peak over the floor, and its width at half that, are within [`STREAK_ERROR`] of
/// 1,024 paths a pixel's, at three heights. The split sum's lookup draws the first as a round glow
/// 2 to 2.3 times as wide at a third of the peak, and shows a seventh to a fifth of the second.
/// The raster's light is its view's in 8 bits, at an exposure that keeps the streaks under white.
pub(crate) fn a_windows_reflection_under_taa_streaks_as_the_paths_do() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 144;
    const EXPOSURE: f32 = 0.25;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(windowed_sky(&mut stores.textures));
    let mut draws = Draws::default();
    for (x, roughness) in [(-20.0, 0.25), (20.0, 0.5)] {
        let material = Material {
            base_color: Vec4::new(0.15, 0.15, 0.15, 1.0),
            workflow: metallic(0.0, roughness),
            ..Material::default()
        };
        let material = stores.materials.add(&material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let half = Mat4::from_translation(Vec3::new(x, 0.0, -26.0))
            * Mat4::from_rotation_x(-FRAC_PI_2)
            * Mat4::from_scale(Vec3::new(40.0, 60.0, 1.0));
        draws.push_draw(half, &draw, 0);
    }
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.5, 6.0),
        rotation: Quat::from_rotation_x(-0.21),
        projection: Projection::Perspective {
            fov: PI / 4.0,
            near: 0.1,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for _ in 0..TAA_SETTLES {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            exposure: EXPOSURE,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let raster: Vec<f32> = (frame_light(&mut renderer, ColorSpace::Srgb, Hdr::default()).iter())
        .map(|&light| luminance(light) / EXPOSURE)
        .collect();
    renderer.read_light(true);
    let traced: Vec<f32> = (traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        1024,
        TRACED_BOUNCES,
    )
    .iter())
    .map(|&light| luminance(light))
    .collect();
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (side, columns) in [("0.25", 0..width / 2), ("0.5", width / 2..width)] {
        for y in [52, 72, 96] {
            assert!(y + 1 < height, "a row inside the view");
            let [raster, traced] =
                [&raster, &traced].map(|light| streak(light, width, y, columns.clone()));
            let [peak, across] = [raster[0] / traced[0] - 1.0, raster[1] / traced[1] - 1.0];
            let line = format!(
                "roughness {side} at row {y}: peak {:+.1}%, width {:+.1}% ({:.1} pixels)",
                100.0 * peak,
                100.0 * across,
                traced[1]
            );
            if misses(peak, STREAK_ERROR[0]) || misses(across, STREAK_ERROR[1]) {
                missed.push(line.clone());
            }
            found.push(line);
        }
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "a window's streak under TAA strays from the paths': {}",
        missed.join("; ")
    );
}

/// How far [`a_windows_reflection_under_taa_streaks_as_the_paths_do`]'s streaks may stray from the
/// paths': their peaks, then their widths.
///
/// The peaks are within 1% at roughness 0.25, and 2.5% to 6.5% under at 0.5, the most at the far
/// row, where each tap's blur spreads the window. The widths are within 7%.
const STREAK_ERROR: [f32; 2] = [0.1, 0.1];

/// A streak's peak over its floor in rows `y - 1` to `y + 1` of `light`, `width` across, among
/// `columns`, and its width in pixels where it's over half that: each column the three rows' mean,
/// the floor their least, the edges found between pixels.
fn streak(light: &[f32], width: usize, y: usize, columns: std::ops::Range<usize>) -> [f32; 2] {
    let columns: Vec<usize> = columns.collect();
    let mean = |x: usize| (y - 1..=y + 1).map(|y| light[y * width + x]).sum::<f32>() / 3.0;
    let row: Vec<f32> = (0..columns.len())
        .map(|i| {
            let near = i.saturating_sub(2)..(i + 3).min(columns.len());
            let count = near.len() as f32;
            near.map(|i| mean(columns[i])).sum::<f32>() / count
        })
        .collect();
    let floor = row.iter().copied().fold(f32::MAX, f32::min);
    let (top, peak) = (row.iter().copied().enumerate()).fold((0, f32::MIN), |most, (x, value)| {
        if value > most.1 { (x, value) } else { most }
    });
    let half = floor + (peak - floor) / 2.0;
    // Where the row falls through `half` from `from` stepping by `step`, between pixels.
    let edge = |step: isize| {
        let mut x = top as isize;
        while (0..row.len() as isize).contains(&(x + step)) && row[(x + step) as usize] >= half {
            x += step;
        }
        let next = x + step;
        if !(0..row.len() as isize).contains(&next) {
            return x as f32;
        }
        let (inside, outside) = (row[x as usize], row[next as usize]);
        x as f32 + step as f32 * (inside - half) / (inside - outside)
    };
    [peak - floor, edge(1) - edge(-1)]
}

/// Paths traced read nothing the view's raster passes make.
///
/// A sunlit floor under an atmosphere traces the same with the sun's shadow maps, ambient occlusion
/// and reflections as without them.
pub(crate) fn path_traced_light_leaves_the_rasters_passes_alone() {
    const SIZE: u32 = 32;
    let traced_floor = |passes: bool| {
        let mut renderer = tracing_renderer(SIZE, SIZE)?;
        let mut stores = Stores {
            atmosphere: Some(Atmosphere::EARTH),
            lights: vec![sun(Vec3::new(0.3, -1.0, 0.2), passes.then_some(20.0))],
            ambient_occlusion: passes.then(AmbientOcclusion::default),
            reflections: passes.then(Reflections::default),
            ..Stores::default()
        };
        let square = model_square(&mut stores.meshes);
        let gray = Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, 0.5),
            ..Material::default()
        };
        let gray = stores.materials.add(&gray);
        let floor = MeshDraw::with_material(square, gray, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 3.0, 4.0),
            rotation: Quat::from_rotation_x(-0.6),
            projection: Projection::Perspective {
                fov: PI / 4.0,
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        Some(traced(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            &draws,
            4,
        ))
    };
    let Some(without) = traced_floor(false) else {
        return;
    };
    let with = traced_floor(true).expect("a GPU with ray queries once");
    assert!(
        without.iter().any(|&byte| byte > 0),
        "the floor shows nothing"
    );
    assert!(
        with == without,
        "the raster's passes changed the paths traced"
    );
}

/// A finished view keeps its light as the frames remake its buffers smaller.
///
/// The floor is lit by squares alone. The view and its emitters first take more than twice the
/// memory they end with, so after [`BUFFER_SHRINK_WINDOW`] frames the frames remake the paths' sums
/// and the emitters' tree, both zeros. Paths are seeded by their number, so the light traced again
/// is the same.
pub(crate) fn path_traced_light_outlives_its_buffers_shrinking() {
    const SIZE: u32 = 64;
    const SAMPLES: u32 = 16;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let glowing = stores.materials.add(&Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::splat(4.0),
        double_sided: true,
        ..Material::default()
    });
    let [floor, glowing] = [white, glowing].map(|material| {
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let lit_by = |squares: u32| {
        let mut draws = Draws::default();
        draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
        for i in 0..squares {
            let at = Vec3::new(i as f32 * 0.5, 2.5, 0.0);
            draws.push_draw(facing_up(0.4, at), &glowing, u64::from(i) + 1);
        }
        draws
    };
    let (many, one) = (lit_by(32), lit_by(1));
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 2.0, 10.0);
    let (large, small) = (filling([SIZE; 2]), filling([SIZE / 2; 2]));
    settle(&mut renderer, &mut stores, large, viewpoint, &many);
    traced(&mut renderer, &mut stores, large, viewpoint, &many, SAMPLES);
    let mut finished = || traced(&mut renderer, &mut stores, small, viewpoint, &one, SAMPLES);
    let before = finished();
    let view = region(&before, SIZE, [0, 0], [SIZE / 2; 2]);
    let lit = view.chunks(4).filter(|pixel| pixel[1] > 0).count();
    assert!(lit * 2 > view.len() / 4, "only {lit} pixels are lit");
    // The first window may hold a frame of the large view: the second has none.
    for frame in 0..2 * BUFFER_SHRINK_WINDOW {
        assert!(
            finished() == before,
            "the view changed after {frame} frames"
        );
    }
    shut_down(renderer);
}

/// Paths traced accumulate until the view moves.
///
/// A white diffuse floor is seen straight down, under a sky bright over half its azimuths and black
/// over the rest. So every path brings the bright half's light or none, and every pixel expects the
/// same. The floor's pixels vary about 4 times less at 256 paths a pixel than at 64. A moved
/// viewpoint starts the count over.
pub(crate) fn path_traced_light_accumulates_until_the_view_moves() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [16, 8], |x, _| {
        if x < 8 { [0.6; 3] } else { [0.0; 3] }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    // Only diffuse: a specular color of 0 reflects nothing.
    let white = Material {
        base_color: Vec4::ONE,
        workflow: Workflow::SpecularGlossiness {
            specular: Vec3::ZERO,
            glossiness: 0.0,
        },
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let variance = |frame: &[u8]| {
        let values: Vec<f32> = frame.chunks(4).map(|pixel| decoded(pixel[1])).collect();
        let mean = values.iter().sum::<f32>() / values.len() as f32;
        values.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / values.len() as f32
    };
    let few = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    // One path per frame crosses the 128-frame shrink window even on a fast GPU.
    // Relocating the scene's tables must preserve every accumulated path.
    for samples in 65..=256 {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(samples),
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        assert_eq!(renderer.path_traced(), Some(samples));
    }
    let many = frame_pixels(&mut renderer);
    let ratio = variance(&few) / variance(&many);
    assert!(
        (3.4..4.6).contains(&ratio),
        "variance fell {ratio:.2} times"
    );
    // Unbounded accumulation continues past the prior cap on every still frame.
    let mut prev = renderer.path_traced().expect("paths traced");
    assert_eq!(prev, 256);
    for _ in 0..3 {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: None,
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let now = renderer.path_traced().expect("paths traced");
        assert!(now > prev, "unbounded accumulation stopped at {now}");
        prev = now;
    }
    let moved = looking_down(Vec3::new(0.1, 2.0, 0.0), 4.0, 4.0);
    let data = RenderData {
        view_mode: Some(ViewMode::PathTraced {
            samples: None,
            bounces: TRACED_BOUNCES,
        }),
        ..stores.data(viewport, moved, &draws)
    };
    render_without_ui(&mut renderer, data);
    let restarted = renderer.path_traced().expect("paths traced after move");
    assert!(
        restarted < 256,
        "{restarted} paths a pixel after the view moved"
    );
    // Unbounded accumulation continues cleanly right after a restart too.
    render_without_ui(
        &mut renderer,
        RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: None,
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, moved, &draws)
        },
    );
    assert!(
        renderer
            .path_traced()
            .is_some_and(|taken| taken > restarted),
        "{:?} paths a pixel on the frame after restarting unbounded",
        renderer.path_traced()
    );
}

/// Two-level block summation across the 4,096-path block boundary is invariant to frame splits,
/// keeps expected radiance, and continues past the boundary when unbounded (`samples: None`).
pub(crate) fn path_traced_block_summation_matches_across_frame_splits() {
    const SIZE: u32 = 4;
    const BLOCK: u32 = 4_096;
    const TOTAL: u32 = BLOCK + 104;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    if renderer.gpu_name().contains("llvmpipe") {
        harness::skip("4,200 paths take too many frames on lavapipe");
        return;
    }
    renderer.read_light(true);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [16, 8], |x, _| {
        if x < 8 { [0.6; 3] } else { [0.0; 3] }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: Workflow::SpecularGlossiness {
            specular: Vec3::ZERO,
            glossiness: 0.0,
        },
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

    // Split 1: pause at exact `SUM_BLOCK` (4,096), then continue to `TOTAL` (4,200).
    let _ = traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        BLOCK,
        0,
    );
    let split = traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        TOTAL,
        0,
    );

    // Restart by shifting viewpoint for one frame, then trace `TOTAL` straight from 0.
    let reset = looking_down(Vec3::new(0.25, 2.0, 0.0), 4.0, 4.0);
    render_without_ui(
        &mut renderer,
        RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(1),
                bounces: 0,
            }),
            ..stores.data(viewport, reset, &draws)
        },
    );
    let straight = traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        TOTAL,
        0,
    );

    assert_eq!(split.len(), straight.len());
    for (i, (a, b)) in split.iter().zip(&straight).enumerate() {
        assert_eq!(
            a.to_array().map(f32::to_bits),
            b.to_array().map(f32::to_bits),
            "pixel {i} differed across block boundary split: {a:?} vs {b:?}"
        );
    }
    // Half the sky is 0.6 and half is 0.0, so white Lambertian floor expects ~0.3 linear light.
    let mean = split.iter().map(|c| c.y).sum::<f32>() / split.len() as f32;
    assert!(
        (0.27..0.33).contains(&mean),
        "expected mean near 0.30 across 4,200 paths, got {mean:.4}"
    );

    // Continuing with `samples: None` keeps accumulating past `TOTAL`.
    let mut prev = renderer.path_traced().expect("paths traced");
    assert_eq!(prev, TOTAL);
    for _ in 0..2 {
        render_without_ui(
            &mut renderer,
            RenderData {
                view_mode: Some(ViewMode::PathTraced {
                    samples: None,
                    bounces: 0,
                }),
                ..stores.data(viewport, viewpoint, &draws)
            },
        );
        let now = renderer.path_traced().expect("paths traced");
        assert!(now > prev, "unbounded accumulation stopped at {now}");
        prev = now;
    }
}

/// Path-traced masks cover the view like the raster draws them.
///
/// A fence of bars is a masked unlit black square whose texture's alpha is 0 between its bars. It's
/// seen up close under a sky of one color. The share of the view it covers, traced, is within 0.05
/// of the raster's, which draws each pixel's center. Its holes show the sky, and its bars hide it.
/// So rays test a masked material's candidates by its cutoff.
///
/// The square is traced opaque first, so rays find it as built for that, until a masked instance
/// needs it tested.
pub(crate) fn path_traced_masks_cover_as_the_raster_draws_them() {
    const SIZE: u32 = 64;
    const BARS: u32 = 8;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    const SKY: f32 = 0.5;
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    // Each bar is a texel of alpha 1, with a texel of 0 between bars. Sampled nearest, so the
    // edges are sharp.
    let texels: Vec<u8> = (0..2 * BARS)
        .flat_map(|x| [0, 0, 0, if x % 2 == 0 { 255 } else { 0 }])
        .collect();
    let bars = (stores.textures).add("bars", [2 * BARS, 1], &texels, Texels::Color(Mipmaps::None));
    let fence = Material {
        base_color_texture: Sampled {
            texture: bars.expect("a texture"),
            nearest: true,
            wrap: Wrap::Clamp,
        },
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        unlit: true,
        ..Material::default()
    };
    let fence = stores.materials.add(&fence);
    let solid = stores.materials.add(&Material {
        unlit: true,
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let fence = MeshDraw::with_material(square, fence, &stores.materials, &mut stores.shaders);
    let solid = MeshDraw::with_material(square, solid, &stores.materials, &mut stores.shaders);
    // The fence fills the view, a little turned, so bars' edges fall between pixels' centers.
    let turned = Quat::from_rotation_z(0.1);
    let placed =
        Mat4::from_rotation_translation(turned, Vec3::ZERO) * Mat4::from_scale(Vec3::splat(2.0));
    let mut draws = Draws::default();
    draws.push_draw(placed, &fence, 0);
    let mut solid_draws = Draws::default();
    solid_draws.push_draw(placed, &solid, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.2,
            near: 1.0,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &solid_draws,
    );
    traced(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &solid_draws,
        1,
    );
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = frame_pixels(&mut renderer);
    let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    // How much of each pixel hides the sky, from its light.
    let covered = |frame: &[u8]| {
        let pixels = frame.chunks(4);
        let count = pixels.len() as f32;
        pixels
            .map(|pixel| 1.0 - decoded(pixel[1]) / SKY)
            .sum::<f32>()
            / count
    };
    let [raster, traced] = [&raster, &traced].map(|frame| covered(frame));
    assert!(
        (0.3..0.7).contains(&raster),
        "the raster's fence covers {raster:.3} of the view"
    );
    assert!(
        (traced - raster).abs() < 0.05,
        "the fence covers {traced:.3} of the view traced, {raster:.3} drawn"
    );
}

/// Opacity micromaps change no pixel. Two masked squares over a white floor, under a sky and a sun,
/// seen at a slant: their texture's alpha is 1 in discs and 0 between, read twice across, one
/// filtered bilinear and one nearest, times their vertices' alpha, 0.3 to 1, so the cutoff of 0.5
/// crosses discs. Traced with micromaps and without (`Settings::micromaps: Some(false)`), the
/// pixels are equal, byte for byte: a known micro-triangle changes no path, so one marked wrong
/// would show. With micromaps, tracing starts over once, as their BLASes come in.
pub(crate) fn path_traced_micromaps_change_no_pixel() {
    const SIZE: u32 = 64;
    const SAMPLES: u32 = 32;
    let render = |micromaps: bool| {
        let settings = Settings {
            tracing: Tracing::Queried,
            micromaps: Some(micromaps),
            ..settings(None)
        };
        let mut renderer = match Renderer::headless_on(&harness::instance(), &settings, SIZE, SIZE)
        {
            Ok(renderer) => renderer,
            Err(error) => {
                let skipped = [
                    gg_gpu::codes::GPU_NO_RAY_QUERY,
                    gg_gpu::codes::GPU_NO_MICROMAPS,
                ];
                assert!(skipped.contains(&error.code()), "{error:#}");
                harness::skip(format!("micromaps unavailable: {error}"));
                return None;
            }
        };
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.3; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights.push(sun(Vec3::new(-0.3, -1.0, -0.4), None));
        // Discs of radius 11 texels every 32, of alpha 1 in a texture 64 across: a micro-triangle
        // at level 5 reads about 6 texels across, so many fall inside a disc or between them.
        let texels: Vec<u8> = (0..64 * 64)
            .flat_map(|i| {
                let (x, y) = ((i % 64) as f32 + 0.5, (i / 64) as f32 + 0.5);
                let (dx, dy) = (x % 32.0 - 16.0, y % 32.0 - 16.0);
                let alpha = if dx * dx + dy * dy < 121.0 { 255 } else { 0 };
                [200, 120, 60, alpha]
            })
            .collect();
        let discs = (stores.textures).add("discs", [64, 64], &texels, Texels::Color(Mipmaps::None));
        let discs = discs.expect("a texture");
        let masked = |nearest| Material {
            base_color_texture: Sampled {
                texture: discs,
                nearest,
                wrap: Wrap::Repeat,
            },
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            double_sided: true,
            ..Material::default()
        };
        // As `model_square`, its texture twice across, its corners' alpha 0.3 to 1.
        let corner = |[x, y]: [f32; 2], uv: [f32; 2], alpha| ModelVertex {
            position: Vec3::new(x, y, 0.0),
            uv: Vec2::from(uv),
            color: Vec4::new(1.0, 1.0, 1.0, alpha),
            normal: Vec3::Z,
            tangent: Vec4::X,
        };
        let corners = [
            corner([-0.5, -0.5], [0.0, 2.0], 0.3),
            corner([0.5, -0.5], [2.0, 2.0], 1.0),
            corner([0.5, 0.5], [2.0, 0.0], 1.0),
            corner([-0.5, 0.5], [0.0, 0.0], 0.7),
        ];
        let faded = add_model(
            &mut stores.meshes,
            "faded square",
            &corners,
            &[0, 1, 2, 2, 3, 0],
        );
        let square = model_square(&mut stores.meshes);
        let (materials, shaders) = (&mut stores.materials, &mut stores.shaders);
        let mut draw = |mesh, material: &Material| {
            let material = materials.add(material);
            MeshDraw::with_material(mesh, material, materials, shaders)
        };
        let floor = draw(square, &Material::default());
        let [bilinear, nearest] = [false, true].map(|nearest| draw(faded, &masked(nearest)));
        let mut draws = Draws::default();
        draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
        let tilted = |angle: f32, at: Vec3| {
            facing_up(2.5, at) * Mat4::from_rotation_y(angle) * Mat4::from_rotation_x(0.3)
        };
        draws.push_draw(tilted(0.4, Vec3::new(-0.6, 1.0, 0.2)), &bilinear, 0);
        draws.push_draw(tilted(-0.5, Vec3::new(0.7, 1.8, -0.3)), &nearest, 0);
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 4.0, 4.0),
            rotation: Quat::from_rotation_x(-FRAC_PI_4),
            projection: Projection::Perspective {
                fov: 0.9,
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        // Each frame's paths, until the pixels have taken them all.
        let mut taken = Vec::new();
        for _ in 0..4 * SAMPLES {
            let data = RenderData {
                view_mode: Some(ViewMode::PathTraced {
                    samples: Some(SAMPLES),
                    bounces: TRACED_BOUNCES,
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            taken.push(renderer.path_traced().expect("paths traced"));
            if taken.last() == Some(&SAMPLES) {
                break;
            }
        }
        assert_eq!(taken.last(), Some(&SAMPLES), "{taken:?}");
        let restarts = taken.windows(2).filter(|w| w[1] < w[0]).count();
        assert_eq!(restarts, usize::from(micromaps), "{taken:?}");
        Some(frame_pixels(&mut renderer))
    };
    let Some(over) = render(true) else {
        return;
    };
    let tested = render(false).expect("a GPU with micromaps traces rays without");
    let differ = (over.chunks(4).zip(tested.chunks(4)))
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(differ, 0, "{differ} pixels differ with micromaps");
    // Some of each: the squares, their holes, the floor through them, and the sky.
    let distinct: HashSet<&[u8]> = over.chunks(4).collect();
    assert!(distinct.len() > 64, "{} colors", distinct.len());
}

/// A black dielectric floor of roughness 0.5 under two glowing squares, one facing it and one away,
/// and no other light, seen straight down: small squares, then small ones over a pane of
/// transmission 0.8, then large ones, then small ones with the facing one drawn twice in one place,
/// then small ones among 16 squares 50 away, each of 1,000 times their power, half facing the floor,
/// then small ones beside 16 squares low to the side, each of 10 times their power, behind a wall
/// that hides them from the reflection. Each pixel the reflection covers shows within half to twice
/// its light, and their mean within 2% of it: GGX's single scattering (Smith's height-correlated G,
/// the dielectric's own F), scaled as Multiscatter GGX scales it ([`Dielectric`]), integrated over
/// each square facing the floor in f64, times what the pane passes.
/// Paths that find a small square only by hitting it bring all its light in a few: most pixels
/// black, some far too bright. The large one, which both ways find, checks they weigh each other
/// right. A square drawn twice shows once, as a path hits one copy: picked from both, nearly twice.
/// Picked by power alone, the near square would be picked once in 16,000 among the far ones. The
/// hidden squares lie far off the floor's lobe, which the tree doesn't weigh, so they take most
/// picks: there only the mean is held, as pixels show 0.2 to 2.25 times their light.
pub(crate) fn path_traced_emitters_in_rough_reflections_converge() {
    const SIZE: u32 = 64;
    const HEIGHT: f32 = 1.5;
    const ROUGHNESS: f32 = 0.5;
    // Each case: its squares' side and light, whether the pane is between, whether the facing
    // square is drawn twice, whether the far squares are there, and whether the hidden ones are.
    let cases = [
        (0.05, 5000.0, false, false, false, false),
        (0.05, 5000.0, true, false, false, false),
        (1.0, 7.0, false, false, false, false),
        (0.05, 5000.0, false, true, false, false),
        (0.05, 5000.0, false, false, true, false),
        (0.05, 5000.0, false, false, false, true),
    ];
    let facing = Vec3::new(-0.15, HEIGHT, 0.0);
    // Unit squares in a row along Z, every other one facing the floor.
    let far: [Vec3; 16] = std::array::from_fn(|i| Vec3::new(50.0, HEIGHT, 2.0 * i as f32 - 15.0));
    // Squares of side 0.2 in a row along Z, facing the floor, 14 degrees over its horizon from the
    // reflection, behind a wall at x 1.2 and 1 high.
    let hidden: [Vec3; 16] = std::array::from_fn(|i| Vec3::new(2.0, 0.5, 0.2 * i as f32 - 1.5));
    // The light the floor reflects straight up at `p` from a square facing it at `center`, of
    // `side` and giving off `glow`, times what passes toward it at each way's cosine.
    let floor_dielectric = Dielectric::of(1.0);
    // Seen straight down.
    let floor_again = floor_dielectric.again(1.0, f64::from(ROUGHNESS));
    let reflected = |p: DVec3, center: Vec3, side: f64, glow: f64, passed: &dyn Fn(f64) -> f64| {
        const STEPS: u32 = 16;
        let alpha2 = math::libm::pow(f64::from(ROUGHNESS), 4.0);
        let lambda = |cosine: f64| {
            let tangent2 = (1.0 - cosine * cosine) / (cosine * cosine);
            0.5 * ((1.0 + alpha2 * tangent2).sqrt() - 1.0)
        };
        let across = |k: u32| side * ((f64::from(k) + 0.5) / f64::from(STEPS) - 0.5);
        let mut sum = 0.0;
        for i in 0..STEPS {
            for j in 0..STEPS {
                let q = center.as_dvec3() + DVec3::new(across(i), 0.0, across(j));
                let to = q - p;
                let distance2 = to.length_squared();
                let l = to / distance2.sqrt();
                let h = (l + DVec3::Y).normalize();
                let spread = h.y * h.y * (alpha2 - 1.0) + 1.0;
                let distribution = alpha2 / (std::f64::consts::PI * spread * spread);
                let masking = 1.0 / (1.0 + lambda(l.y));
                let fresnel = (1.0 + floor_again) * floor_dielectric.fresnel(h.y);
                // The BRDF times the cosine, D G F / 4 with the view on the normal, times the
                // square's solid angle, its area times its cosine, l.y, over the distance squared.
                sum += distribution * masking * fresnel / 4.0 * l.y / distance2 * passed(l.y);
            }
        }
        sum * glow * side * side / f64::from(STEPS * STEPS)
    };
    // The pane is smooth, white and thin: its glass's share of what its slab lets through.
    let through_pane = |cosine: f64| 0.8 * slab_passes(cosine, 1.5, DVec3::ONE).x;
    for (side, glow, pane, twice, far_too, hidden_too) in cases {
        let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
            return;
        };
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let materials = [
            Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: metallic(0.0, ROUGHNESS),
                ..Material::default()
            },
            Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: metallic(1.0, 1.0),
                emissive: Vec3::splat(glow),
                ..Material::default()
            },
            Material {
                base_color: Vec4::ONE,
                workflow: metallic(0.0, 0.0),
                double_sided: true,
                transmission: 0.8,
                ..Material::default()
            },
            // Black, with a specular color of 0: it reflects nothing.
            Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: Workflow::SpecularGlossiness {
                    specular: Vec3::ZERO,
                    glossiness: 0.0,
                },
                ..Material::default()
            },
        ];
        let [floor, glowing, glass, wall] = materials.map(|material| {
            let material = stores.materials.add(&material);
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
        });
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        // Above where the view's rays start, 1 above the floor, so only reflections show them.
        let down = Quat::from_rotation_x(FRAC_PI_2);
        let scale = Vec3::new(side, side, 1.0);
        let facing_down = Mat4::from_scale_rotation_translation(scale, down, facing);
        draws.push_draw(facing_down, &glowing, 0);
        if twice {
            draws.push_draw(facing_down, &glowing, 0);
        }
        let away = facing + Vec3::new(side + 0.25, 0.0, 0.0);
        draws.push_draw(facing_up(side, away), &glowing, 0);
        let far_glow = 1000.0 * glow * side * side;
        let brighter = Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(1.0, 1.0),
            emissive: Vec3::splat(far_glow),
            ..Material::default()
        };
        let brighter = stores.materials.add(&brighter);
        let brighter =
            MeshDraw::with_material(square, brighter, &stores.materials, &mut stores.shaders);
        for (i, &at) in far.iter().enumerate().filter(|_| far_too) {
            let placed = if i % 2 == 0 {
                Mat4::from_rotation_translation(down, at)
            } else {
                facing_up(1.0, at)
            };
            draws.push_draw(placed, &brighter, 0);
        }
        if hidden_too {
            let hidden_glow = 10.0 * glow * side * side / 0.04;
            let hidden_material = Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: metallic(1.0, 1.0),
                emissive: Vec3::splat(hidden_glow),
                ..Material::default()
            };
            let hidden_material = stores.materials.add(&hidden_material);
            let hidden_draw = MeshDraw::with_material(
                square,
                hidden_material,
                &stores.materials,
                &mut stores.shaders,
            );
            let small = Vec3::new(0.2, 0.2, 1.0);
            for &at in &hidden {
                let placed = Mat4::from_scale_rotation_translation(small, down, at);
                draws.push_draw(placed, &hidden_draw, 0);
            }
            // Facing the reflection, from z -3 to 3 and y -1 to 1.
            let toward = Quat::from_rotation_y(-FRAC_PI_2);
            let placed = Mat4::from_scale_rotation_translation(
                Vec3::new(6.0, 2.0, 1.0),
                toward,
                Vec3::new(1.2, 0.0, 0.0),
            );
            draws.push_draw(placed, &wall, 0);
        }
        if pane {
            draws.push_draw(facing_up(4.0, Vec3::new(0.0, 1.25, 0.0)), &glass, 0);
        }
        let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 256);
        let passed: &dyn Fn(f64) -> f64 = if pane { &through_pane } else { &|_| 1.0 };
        // 16 pixels a unit, from -2; each pixel's light the mean of 4 by 4 points across it.
        let at = |pixel: u32, k: u32| (f64::from(pixel) + (f64::from(k) + 0.5) / 4.0) / 16.0 - 2.0;
        let mut sums = [0.0f64; 2];
        let mut ratios = [f64::INFINITY, 0.0f64];
        for y in 24..=40 {
            for x in 24..=40 {
                let mut expected = 0.0;
                for a in 0..4 {
                    for b in 0..4 {
                        let p = DVec3::new(at(x, a), 0.0, at(y, b));
                        let near = reflected(p, facing, f64::from(side), f64::from(glow), passed);
                        let far_light: f64 = (far.iter().step_by(2).filter(|_| far_too))
                            .map(|&at| reflected(p, at, 1.0, f64::from(far_glow), passed))
                            .sum();
                        expected += (near + far_light) / 16.0;
                    }
                }
                let [r, g, b, _] = pixel_at(&frame, SIZE, [x, y]);
                let shown = f64::from(decoded(r) + decoded(g) + decoded(b)) / 3.0;
                sums[0] += shown;
                sums[1] += expected;
                ratios = [
                    ratios[0].min(shown / expected),
                    ratios[1].max(shown / expected),
                ];
            }
        }
        let case = format!(
            "squares of side {side}{}{}{}{}",
            if pane { " over the pane" } else { "" },
            if twice { ", the facing one twice" } else { "" },
            if far_too {
                " among far brighter ones"
            } else {
                ""
            },
            if hidden_too {
                " beside hidden brighter ones"
            } else {
                ""
            }
        );
        assert!(
            hidden_too || (ratios[0] > 0.5 && ratios[1] < 2.0),
            "{case}: pixels show {:.2} to {:.2} times their light",
            ratios[0],
            ratios[1]
        );
        let [shown, expected] = sums.map(|sum| sum / 289.0);
        let off = (shown / expected - 1.0).abs();
        assert!(
            off < 0.02,
            "{case}: the reflection shows {shown:.4} against {expected:.4}, {off:.3} off"
        );
    }
}

/// Path-traced light is even where a normal map turns the normal from the view.
///
/// A white floor of roughness 0.5 is [`floor_turned_from_the_view`]. Every pixel expects the same
/// light, and no traced pixel is 3 times their median (1.7 here). Picking the diffuse lobe by the
/// reflectance toward the view, nearly 1 there, would fail. It takes the lobe once in thousands of
/// paths and weighs it thousands of times, so specks show on a floor whose median is nearly black.
pub(crate) fn path_traced_light_is_even_where_a_normal_map_turns_from_the_view() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let (draws, viewpoint) = floor_turned_from_the_view(&mut stores, metallic(0.0, 0.5));
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    let mut lights: Vec<f32> = (frame.as_chunks::<4>().0.iter())
        .map(|&[r, g, b, _]| luminance(Vec3::new(decoded(r), decoded(g), decoded(b))))
        .collect();
    lights.sort_by(f32::total_cmp);
    let median = lights[lights.len() / 2];
    let brightest = lights[lights.len() - 1];
    assert!(
        median > 0.01 && brightest < 3.0 * median,
        "the floor's brightest pixel is {brightest}, its median {median}"
    );
}

/// Metal whose normal map turns away from the view reflects nothing traced, as in Cycles, and the
/// raster keeps its grazing reflection via `adapt_normal`.
///
/// A white metal floor of roughness 0.5 is [`floor_turned_from_the_view`], under a uniform sky of
/// 0.5. The raster pulls the shading normal back into the visible hemisphere, so it neither blacks
/// out nor blows up past `1.02 * sky`. It agrees with paths traced of a floor whose map holds the
/// normal it turns to ([`turned_by_the_raster`]).
pub(crate) fn metal_turned_from_the_view_reflects_no_sky() {
    const SIZE: u32 = 32;
    const SKY: f32 = 0.5;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let (draws, viewpoint) = floor_turned_from_the_view(&mut stores, metallic(1.0, 0.5));
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = light_read(&renderer);
    let view = (viewport, viewpoint, &draws);
    let away = traced_light(&mut renderer, &mut stores, view, 16, TRACED_BOUNCES);
    assert!(
        away.iter().all(|&pixel| pixel == Vec3::ZERO),
        "metal turned from the view reflects traced"
    );
    // The square's +Y runs away from the view.
    let down = -FRAC_1_SQRT_2;
    let turned = turned_by_the_raster(FLOOR_TURNED, Vec3::new(0.0, down, -down), 0.5);
    let (draws, _) = floor_turned_by(&mut stores, metallic(1.0, 0.5), turned);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let view = (viewport, viewpoint, &draws);
    let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
    for (i, &pixel) in raster.iter().enumerate() {
        assert!(pixel.is_finite(), "raster pixel {i} is non-finite: {pixel}");
        let lum = luminance(pixel);
        assert!(
            lum > 0.01 && lum <= 1.02 * SKY,
            "raster pixel {i} out of physical grazing bounds (0.01, {:.3}]: {lum:.4} ({pixel})",
            1.02 * SKY
        );
    }
    for (i, &pixel) in traced.iter().enumerate() {
        assert!(pixel.is_finite(), "traced pixel {i} is non-finite: {pixel}");
    }
    let mean =
        |pixels: &[Vec3]| luminance(pixels.iter().copied().sum::<Vec3>() / pixels.len() as f32);
    let [raster_lum, traced_lum] = [mean(&raster), mean(&traced)];
    for (what, lum) in [("the raster", raster_lum), ("paths traced", traced_lum)] {
        assert!(
            lum > 0.02 && lum <= 1.02 * SKY,
            "{what} mean luminance {lum:.4} out of physical grazing bounds (0.02, {:.3}]",
            1.02 * SKY
        );
    }
    let off = (raster_lum / traced_lum - 1.0).abs();
    assert!(
        off < 0.15,
        "grazing adapted metal diverges: raster={raster_lum:.4}, traced={traced_lum:.4} ({:.1}% off)",
        100.0 * off
    );
    shut_down(renderer);
}

/// The raster's sky light on a normal map's bumps matches paths traced, which take nothing from
/// below the interpolated normal's horizon.
///
/// White Lambertian squares lie under [`graded_sky`], their normals tilted as [`BUMPS`] says. They
/// face straight down, down at 45 degrees, sideways, up at 45 degrees and straight up, each way
/// seen head-on alone. Each square's mean light is within [`BUMPS_SKY_LIGHT_ERROR`] of 256 paths a
/// pixel. The irradiance toward the bent normal alone was up to 9.5% too bright facing up, 42%
/// sideways and 4.7 times the paths' facing down.
pub(crate) fn the_rasters_sky_light_on_bumps_matches_paths_traced() {
    let Some(mut renderer) = tracing_renderer(BUMPS_SIDE, BUMPS_SIDE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    stores.sky = Some(graded_sky(&mut stores.textures));
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    let bumps = bumps(&mut stores, white);
    let viewport = filling([BUMPS_SIDE; 2]);
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (facing, &up) in BUMPS_FACING.iter().enumerate() {
        let (draws, viewpoint) = bumps_facing(&bumps, up, 0.0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let raster = light_read(&renderer);
        let view = (viewport, viewpoint, &draws);
        let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
        for &(at, tilt, toward) in &BUMPS {
            let [raster, traced] = [&raster, &traced].map(|light| bump_light(light, at, 0.0));
            let off = raster / traced - 1.0;
            let line = format!(
                "facing {up} degrees up, tilted {tilt} toward {toward}: {:+.1}%",
                100.0 * off
            );
            if misses(off, BUMPS_SKY_LIGHT_ERROR[facing][(tilt / 30.0) as usize]) {
                missed.push(line.clone());
            }
            found.push(line);
        }
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "the raster's sky light on bumps misses by: {}",
        missed.join("; ")
    );
}

/// How far [`the_rasters_sky_light_on_bumps_matches_paths_traced`]'s squares may stray, as a share
/// of the paths' luminance: by [`BUMPS_FACING`], then by tilt, 0, 30 and 64 degrees.
///
/// Facing up, each is within 0.3%: the ground below the horizon, all a floor's bumps hide, is even.
/// Elsewhere the sky above is graded, so its light round the hidden part's middle isn't that
/// part's. Tilted 64 degrees, the raster is 3.4% over up at 45 degrees, 4.7% under sideways and
/// 8.9% over down at 45 degrees. Facing down, it's up to 11% over tilted 30 degrees and 50% tilted
/// 64, as docs/DEFECTS.md keeps.
const BUMPS_SKY_LIGHT_ERROR: [[f32; 3]; 5] = [
    [0.01, 0.13, 0.6],
    [0.01, 0.025, 0.12],
    [0.01, 0.015, 0.07],
    [0.01, 0.01, 0.05],
    [0.01, 0.01, 0.01],
];

/// The raster's sky reflections on a normal map's bumps under TAA match paths traced.
///
/// [`the_rasters_sky_light_on_bumps_matches_paths_traced`]'s squares are metal of F0 (0.9, 0.8,
/// 0.6) and roughness 0.5, seen 45 degrees off head-on, toward their +Y. Under TAA, the sky's
/// specular light is `sky_lobe`'s taps, and `adapt_normal` keeps bumps tilted 64 degrees away from
/// the view reflecting above zero without blowup. Once TAA settles, each square's mean light stays
/// within physical sky bounds and within [`BUMPS_REFLECTION_ERROR`] of 256 paths a pixel. The paths'
/// squares hold the normals the raster turns theirs to ([`turned_by_the_raster`]).
pub(crate) fn the_rasters_sky_reflections_on_bumps_under_taa_match_paths_traced() {
    let Some(mut renderer) = tracing_renderer(BUMPS_SIDE, BUMPS_SIDE) else {
        return;
    };
    let mut stores = Stores::default();
    stores.sky = Some(graded_sky(&mut stores.textures));
    let sky_peak = (0..GRADED_SKY[1])
        .flat_map(|y| (0..GRADED_SKY[0]).map(move |x| luminance(Vec3::from(graded(x, y)))))
        .fold(0.0f32, f32::max);
    let gold = Material {
        base_color: Vec4::new(0.9, 0.8, 0.6, 1.0),
        workflow: metallic(1.0, 0.5),
        ..Material::default()
    };
    let turned = bumps_turned_by_the_raster(&mut stores, gold, 45.0, 0.5);
    let bumps = bumps(&mut stores, gold);
    let viewport = filling([BUMPS_SIDE; 2]);
    let light = |frame: Vec<u8>| -> Vec<Vec3> {
        (frame.as_chunks::<4>().0.iter())
            .map(|&[r, g, b, _]| Vec3::new(decoded(r), decoded(g), decoded(b)))
            .collect()
    };
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (facing, &up) in BUMPS_FACING.iter().enumerate() {
        let (draws, viewpoint) = bumps_facing(&bumps, up, 45.0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..TAA_SETTLES {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let raster = light(frame_pixels(&mut renderer));
        let (draws, _) = bumps_facing(&turned, up, 45.0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 256);
        let traced = light(frame);
        for &(at, tilt, toward) in &BUMPS {
            let [raster, traced] = [&raster, &traced].map(|light| bump_light(light, at, 45.0));
            let case = format!("facing {up} degrees up, tilted {tilt} toward {toward}");
            if !(raster > 0.0 && traced > 0.0) {
                missed.push(format!(
                    "{case}: blackout (raster={raster:.4}, traced={traced:.4})"
                ));
                continue;
            }
            if raster > 1.02 * sky_peak || traced > 1.02 * sky_peak {
                missed.push(format!(
                    "{case}: exceeds 1.02 * sky peak {:.3} (raster={raster:.4}, traced={traced:.4})",
                    1.02 * sky_peak
                ));
                continue;
            }
            let off = raster / traced - 1.0;
            let line = format!("{case}: {:+.1}%", 100.0 * off);
            if misses(off, BUMPS_REFLECTION_ERROR[facing][(tilt / 30.0) as usize]) {
                missed.push(line.clone());
            }
            found.push(line);
        }
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "the raster's sky reflections on bumps under TAA miss by: {}",
        missed.join("; ")
    );
}

/// How far [`the_rasters_sky_reflections_on_bumps_under_taa_match_paths_traced`]'s squares may
/// stray, as a share of the paths' luminance: by [`BUMPS_FACING`], then by tilt, 0, 30 and 64
/// degrees.
///
/// The raster is within 1.3% untilted, 3.5% tilted 30 degrees and within 9% tilted 64 (including
/// grazing bumps adapted back into the visible hemisphere).
const BUMPS_REFLECTION_ERROR: [[f32; 3]; 5] = [[0.03, 0.06, 0.09]; 5];

/// The raster's sky reflections on a normal map's bumps without TAA match paths traced.
///
/// [`the_rasters_sky_reflections_on_bumps_under_taa_match_paths_traced`]'s gold squares, without
/// antialiasing: the sky's specular light is the split sum's, weighed by GGX's lobe's shares of
/// the sky and the ground, none below the interpolated normal's horizon (shading.slang's
/// `split_sum_light`), with `adapt_normal` keeping bumps tilted 64 degrees away from the view
/// reflecting within physical sky bounds. They lie under [`graded_sky`], then under a sky of one
/// color. Each square's mean light is within [`BUMPS_SPLIT_SUM_ERROR`] of 256 paths a pixel, whose
/// squares hold the normals the raster turns theirs to.
pub(crate) fn the_rasters_sky_reflections_on_bumps_match_paths_traced() {
    let Some(mut renderer) = tracing_renderer(BUMPS_SIDE, BUMPS_SIDE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let gold = Material {
        base_color: Vec4::new(0.9, 0.8, 0.6, 1.0),
        workflow: metallic(1.0, 0.5),
        ..Material::default()
    };
    let turned = bumps_turned_by_the_raster(&mut stores, gold, 45.0, 0.5);
    let bumps = bumps(&mut stores, gold);
    let viewport = filling([BUMPS_SIDE; 2]);
    let graded_img = graded_sky(&mut stores.textures);
    let graded_peak = (0..GRADED_SKY[1])
        .flat_map(|y| (0..GRADED_SKY[0]).map(move |x| luminance(Vec3::from(graded(x, y)))))
        .fold(0.0f32, f32::max);
    let even = SkyImage {
        texture: sky_texture(&mut stores.textures, [8, 4], |_, _| [0.5; 3]),
        luminance: 1.0,
        rotation: 0.0,
    };
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (sky, (named, image, sky_peak)) in
        [("graded", graded_img, graded_peak), ("even", even, 0.5)]
            .into_iter()
            .enumerate()
    {
        stores.sky = Some(image);
        for (facing, &up) in BUMPS_FACING.iter().enumerate() {
            let (draws, viewpoint) = bumps_facing(&bumps, up, 45.0);
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
            let raster = light_read(&renderer);
            let (draws, _) = bumps_facing(&turned, up, 45.0);
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            let view = (viewport, viewpoint, &draws);
            let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
            for &(at, tilt, toward) in &BUMPS {
                let [raster, traced] = [&raster, &traced].map(|light| bump_light(light, at, 45.0));
                let case =
                    format!("{named}, facing {up} degrees up, tilted {tilt} toward {toward}");
                if !(raster > 0.0 && traced > 0.0) {
                    missed.push(format!(
                        "{case}: blackout (raster={raster:.4}, traced={traced:.4})"
                    ));
                    continue;
                }
                if raster > 1.02 * sky_peak || traced > 1.02 * sky_peak {
                    missed.push(format!(
                        "{case}: exceeds 1.02 * sky peak {:.3} (raster={raster:.4}, traced={traced:.4})",
                        1.02 * sky_peak
                    ));
                    continue;
                }
                let off = raster / traced - 1.0;
                let line = format!("{case}: {:+.1}%", 100.0 * off);
                let bound = BUMPS_SPLIT_SUM_ERROR[sky][facing][(tilt / 30.0) as usize];
                if misses(off, bound) {
                    missed.push(line.clone());
                }
                found.push(line);
            }
        }
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "the raster's sky reflections on bumps miss by: {}",
        missed.join("; ")
    );
}

/// How far [`the_rasters_sky_reflections_on_bumps_match_paths_traced`]'s squares may stray, as a
/// share of the paths' luminance: under the graded sky, then the sky of one color; by
/// [`BUMPS_FACING`]; by tilt, 0, 30 and 64 degrees.
///
/// - Under the graded sky, what's left of the split sum's own error stays (docs/DEFECTS.md): the
///   lookup's lobe isn't GGX's toward the view, though weighed by its shares.
/// - Under the sky of one color, the split sum is exact up to the LTC horizon-clip approximation
///   error, including on grazing bumps adapted back into the visible hemisphere.
const BUMPS_SPLIT_SUM_ERROR: [[[f32; 3]; 5]; 2] = [
    [
        [0.07, 0.12, 0.12],
        [0.04, 0.16, 0.20],
        [0.08, 0.12, 0.22],
        [0.05, 0.05, 0.16],
        [0.03, 0.05, 0.16],
    ],
    [[0.01, 0.05, 0.12]; 5],
];

/// The bumps tests' squares ([`the_rasters_sky_light_on_bumps_matches_paths_traced`]): each one's
/// place in a 3 by 3, and its normal map's tilt and the way it tilts, in degrees: 0 toward the
/// square's +X, 90 its +Y. The middle one's map leaves the normal as it is.
const BUMPS: [([i32; 2], f32, f32); 9] = [
    ([0, 0], 0.0, 0.0),
    ([1, 0], 30.0, 0.0),
    ([0, 1], 30.0, 90.0),
    ([-1, 0], 30.0, 180.0),
    ([0, -1], 30.0, 270.0),
    ([1, 1], 64.0, 0.0),
    ([-1, 1], 64.0, 90.0),
    ([-1, -1], 64.0, 180.0),
    ([1, -1], 64.0, 270.0),
];

/// How far up the bumps tests' squares face, in degrees, from straight down to straight up.
const BUMPS_FACING: [f32; 5] = [-90.0, -45.0, 0.0, 45.0, 90.0];

/// The bumps tests' view's pixels across and down.
const BUMPS_SIDE: u32 = 105;

/// The bumps tests' view's pixels per unit of the world.
const BUMPS_PER_UNIT: f32 = 15.0;

/// What each of [`BUMPS`]' normal maps holds, X and Y.
fn bumps_mapped() -> [[u8; 2]; 9] {
    BUMPS.map(|(_, tilt, toward)| {
        let [tilt, toward] = [tilt, toward].map(math::to_radians);
        let sine = math::libm::sinf(tilt);
        [math::libm::cosf(toward), math::libm::sinf(toward)]
            .map(|axis| (255.0 * (0.5 + 0.5 * sine * axis)).round() as u8)
    })
}

/// [`BUMPS`]' squares of `material`, each with its own normal map, added to `stores`.
fn bumps(stores: &mut Stores, material: Material) -> Vec<MeshDraw> {
    mapped_squares(stores, material, bumps_mapped())
}

/// [`bumps`] for paths traced: [`turned_by_the_raster`] seen from `seen` degrees off head-on, toward
/// their +Y, of `roughness`.
fn bumps_turned_by_the_raster(
    stores: &mut Stores,
    material: Material,
    seen: f32,
    roughness: f32,
) -> Vec<MeshDraw> {
    let (sine, cosine) = math::libm::sincosf(math::to_radians(seen));
    let view = Vec3::new(0.0, sine, cosine);
    let maps = bumps_mapped().map(|mapped| turned_by_the_raster(mapped, view, roughness));
    mapped_squares(stores, material, maps)
}

/// The normal map, X and Y, whose normal is the one the raster turns that of `mapped` to on a flat
/// face, +Z, of a metal of `roughness`, seen from unit `view`: shading.slang's `adapt_normal`.
///
/// Paths traced take normal maps' normals as they are, as Cycles does, so a test holds the raster to
/// paths of what it draws.
fn turned_by_the_raster(mapped: [u8; 2], view: Vec3, roughness: f32) -> [u8; 2] {
    let [x, y] = mapped.map(|byte| f32::from(byte) / 255.0 * 2.0 - 1.0);
    let normal = Vec3::new(x, y, (1.0 - x * x - y * y).max(0.0).sqrt());
    let alpha = roughness * roughness;
    let s = (1.0 - alpha) * ((1.0 - alpha).sqrt() + alpha);
    let least = (0.5 * view.z).min(0.01);
    let seen = normal.dot(view);
    if seen >= least && normal.z >= least && 2.0 * seen * normal.z - view.z >= least {
        return mapped;
    }
    let sine = math::libm::hypotf(x, y);
    let toward = Vec3::new(x, y, 0.0) / sine;
    let along = view.dot(toward);
    let farthest = math::libm::atan2f(along, view.z)
        + math::libm::acosf((least / math::libm::hypotf(along, view.z)).clamp(-1.0, 1.0));
    let most = ((1.0 - 0.5 * s) * farthest).min(math::libm::acosf(least));
    if math::libm::atan2f(sine, normal.z) <= most {
        return mapped;
    }
    let turned = toward * math::libm::sinf(most);
    [turned.x, turned.y].map(|axis| (255.0 * (0.5 + 0.5 * axis)).round() as u8)
}

/// Squares of `material`, each with a normal map of one of `maps`' X and Y, added to `stores`.
fn mapped_squares(stores: &mut Stores, material: Material, maps: [[u8; 2]; 9]) -> Vec<MeshDraw> {
    let square = model_square(&mut stores.meshes);
    (maps.into_iter().enumerate())
        .map(|(i, [x, y])| {
            let pixels = [[x, y, 255, 255]; 16];
            let texels = Texels::Map(Map::Normal);
            let name = format!("bumps {i}");
            let added = (stores.textures).add(&name, [4, 4], pixels.as_flattened(), texels);
            let bumped = Material {
                normal_texture: Some(Sampled::of(added.expect("a map"))),
                ..material
            };
            let bumped = stores.materials.add(&bumped);
            MeshDraw::with_material(square, bumped, &stores.materials, &mut stores.shaders)
        })
        .collect()
}

/// [`bumps`]' squares facing `up` degrees up, 2 across and 2.2 apart, and the orthographic
/// viewpoint that sees them from `seen` degrees off head-on, toward their +Y.
fn bumps_facing(bumps: &[MeshDraw], up: f32, seen: f32) -> (Draws, Viewpoint) {
    let turned = Quat::from_rotation_x(-math::to_radians(up));
    let mut draws = Draws::default();
    for (&([x, y], _, _), draw) in BUMPS.iter().zip(bumps) {
        let at = Vec3::new(2.2 * x as f32, 2.2 * y as f32, 0.0);
        let placed = Mat4::from_quat(turned)
            * Mat4::from_translation(at)
            * Mat4::from_scale(Vec3::new(2.0, 2.0, 1.0));
        draws.push_draw(placed, draw, 0);
    }
    let looking = turned * Quat::from_rotation_x(-math::to_radians(seen));
    let viewpoint = Viewpoint {
        position: (looking * Vec3::new(0.0, 0.0, 10.0)).as_dvec3(),
        rotation: looking,
        projection: Projection::Orthographic {
            height: BUMPS_SIDE as f32 / BUMPS_PER_UNIT,
            near: 1.0,
            far: 30.0,
        },
    };
    (draws, viewpoint)
}

/// The mean luminance of `light`, its squares laid out as [`bumps_facing`] lays them out seen from
/// `seen` degrees, over 11 by 11 pixels round the middle of the square at `at`.
fn bump_light(light: &[Vec3], [x, y]: [i32; 2], seen: f32) -> f32 {
    let middle = (BUMPS_SIDE / 2) as i32;
    let apart = 2.2 * BUMPS_PER_UNIT;
    let center = [
        middle + (apart * x as f32) as i32,
        middle - (apart * math::libm::cosf(math::to_radians(seen)) * y as f32) as i32,
    ];
    let mut sum = 0.0;
    for dy in -5..=5 {
        for dx in -5..=5 {
            let at = (center[1] + dy) as u32 * BUMPS_SIDE + (center[0] + dx) as u32;
            sum += luminance(light[at as usize]);
        }
    }
    sum / 121.0
}

/// A white floor of `workflow`, its normal map tilting its normal 64 degrees from the view, under a
/// sky of one color: its draws, and the viewpoint that sees it from +Z, down at 45 degrees. The
/// view is orthographic, so every point is seen at one angle.
fn floor_turned_from_the_view(stores: &mut Stores, workflow: Workflow) -> (Draws, Viewpoint) {
    floor_turned_by(stores, workflow, FLOOR_TURNED)
}

/// The X and Y that [`floor_turned_from_the_view`]'s normal map holds: a Y of about 0.9. It tilts
/// toward the square's +Y, the world's -Z.
const FLOOR_TURNED: [u8; 2] = [128, 242];

/// [`floor_turned_from_the_view`], its normal map holding X and Y of `[x, y]`.
fn floor_turned_by(stores: &mut Stores, workflow: Workflow, [x, y]: [u8; 2]) -> (Draws, Viewpoint) {
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let pixels = [[x, y, 255, 255]; 16];
    let texels = Texels::Map(Map::Normal);
    let added = (stores.textures).add("tilted", [4, 4], pixels.as_flattened(), texels);
    let white = Material {
        base_color: Vec4::ONE,
        workflow,
        normal_texture: Some(Sampled::of(added.expect("a map"))),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let square = model_square(&mut stores.meshes);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 10.0, 10.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_4),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    (draws, viewpoint)
}

/// Draws of [`model_square`] facing up: of `floor`, 40 across at the origin, and of `over`, 2
/// across and 1 above it, over the left half of a 64-pixel view [`looking_down`] from 3 up, 4
/// across. [`over_and_beside`] reads it.
pub(crate) fn square_over_a_floor(stores: &mut Stores, floor: &Material, over: &Material) -> Draws {
    let square = model_square(&mut stores.meshes);
    let [floor, over] = [floor, over].map(|material| {
        let material = stores.materials.add(material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(facing_up(2.0, Vec3::new(-1.0, 1.0, 0.0)), &over, 0);
    draws
}

/// The linear means of `frame`, as [`square_over_a_floor`] lays it out, over the square and
/// beside it.
pub(crate) fn over_and_beside(frame: &[u8]) -> [Vec3; 2] {
    [[16, 32], [48, 32]].map(|center| linear_mean(frame, 64, center, 8))
}

/// Paths walked through the renderer's hierarchies find what ray queries find.
///
/// A ball, a mirrored ball, a masked fence, a pane of glass and a blended square stand over a
/// floor, under a sun and a sky, seen with perspective. Traced both ways, a pixel's paths turn by
/// the same numbers, and shadow rays pass the pane and the square alike. So the two frames differ
/// only where a ray meets a triangle's edge, which each way rounds its own way: in fewer than 2
/// pixels in 100. The walk runs on any GPU, and the comparison where there are ray queries.
pub(crate) fn walked_paths_find_what_ray_queries_find() {
    const SIZE: u32 = 96;
    const BARS: u32 = 8;
    let frame = |walked: bool| {
        WALKED.store(walked, Ordering::Relaxed);
        let renderer = tracing_renderer(SIZE, SIZE);
        WALKED.store(false, Ordering::Relaxed);
        let mut renderer = renderer?;
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.5; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            color: Vec3::splat(3.0),
            ..sun(Vec3::new(-0.4, -1.0, -0.3).normalize(), None)
        }];
        let gray = stores.materials.add(&Material::default());
        let texels: Vec<u8> = (0..2 * BARS)
            .flat_map(|x| [0, 0, 0, if x % 2 == 0 { 255 } else { 0 }])
            .collect();
        let bars =
            (stores.textures).add("bars", [2 * BARS, 1], &texels, Texels::Color(Mipmaps::None));
        let fence = stores.materials.add(&Material {
            base_color_texture: Sampled {
                texture: bars.expect("a texture"),
                nearest: true,
                wrap: Wrap::Clamp,
            },
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            double_sided: true,
            ..Material::default()
        });
        let pane = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.8, 0.7, 1.0),
            workflow: metallic(0.0, 0.0),
            double_sided: true,
            transmission: 0.9,
            ..Material::default()
        });
        let blended = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.3, 0.2, 0.5),
            alpha: AlphaMode::Blend,
            double_sided: true,
            ..Material::default()
        });
        let square = model_square(&mut stores.meshes);
        let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, gray, materials, shaders);
        let fence = MeshDraw::with_material(square, fence, materials, shaders);
        let pane = MeshDraw::with_material(square, pane, materials, shaders);
        let blended = MeshDraw::with_material(square, blended, materials, shaders);
        let ball = MeshDraw::with_material(ball, gray, materials, shaders);
        let mut draws = Draws::default();
        let down = Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0));
        draws.push_draw(
            down * Mat4::from_rotation_x(-FRAC_PI_2) * Mat4::from_scale(Vec3::splat(12.0)),
            &floor,
            0,
        );
        draws.push_draw(Mat4::from_translation(Vec3::new(-1.3, 0.0, 0.0)), &ball, 1);
        // Mirrored, so its triangles wind the other way in the world.
        let mirrored = Mat4::from_scale(Vec3::new(-1.0, 1.2, 0.8));
        draws.push_draw(
            Mat4::from_translation(Vec3::new(1.3, 0.2, -0.5)) * mirrored,
            &ball,
            2,
        );
        let turned = Mat4::from_rotation_y(0.5) * Mat4::from_scale(Vec3::splat(2.0));
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 0.0, 1.5)) * turned,
            &fence,
            3,
        );
        // Behind the balls, their light and shadows on the floor in view.
        draws.push_draw(facing_up(2.4, Vec3::new(1.5, 0.3, -2.6)), &pane, 4);
        draws.push_draw(facing_up(2.4, Vec3::new(-1.5, 0.0, -2.6)), &blended, 5);
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 2.0, 6.0),
            rotation: Quat::from_rotation_x(-0.3),
            projection: Projection::Perspective {
                fov: 0.8,
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 16);
        Some(frame)
    };
    let walked = frame(true).expect("any GPU walks hierarchies");
    // The sun lights the floor, and the balls and the fence shade it.
    let lit = (walked.chunks(4)).filter(|pixel| pixel[1] > 128).count();
    let shaded = (walked.chunks(4)).filter(|pixel| pixel[1] < 64).count();
    let pixels = (SIZE * SIZE) as usize;
    assert!(
        lit * 10 > pixels && shaded * 20 > pixels,
        "{lit} of {pixels} pixels are lit, and {shaded} shaded"
    );
    let Some(queried) = frame(false) else {
        return;
    };
    let differing = (queried.chunks(4).zip(walked.chunks(4)))
        .filter(|(queried, walked)| {
            let levels = queried.iter().zip(*walked);
            levels.into_iter().any(|(a, b)| a.abs_diff(*b) > 4)
        })
        .count();
    assert!(
        differing * 50 < pixels,
        "{differing} of {pixels} pixels differ by more than 4 levels"
    );
}

/// A view showing paths traced shows black if its renderer traces nothing.
///
/// It warns `renderer.no_tracing` once at any number of frames asking, and says no path was
/// traced.
pub(crate) fn a_renderer_tracing_nothing_shows_black(log: &Path) {
    const SIZE: u32 = 8;
    let settings = Settings {
        tracing: Tracing::Off,
        ..settings(None)
    };
    let mut renderer =
        Renderer::headless_on(&harness::instance(), &settings, SIZE, SIZE).expect("a renderer");
    let mut stores = Stores::default();
    let draws = Draws::default();
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint::default();
    let warned = || logged(log, codes::RENDERER_NO_TRACING);
    let before = warned();
    for _ in 0..3 {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(4),
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    assert_eq!(renderer.path_traced(), None);
    let frame = frame_pixels(&mut renderer);
    assert!(
        frame.chunks(4).all(|pixel| pixel == [0, 0, 0, 255]),
        "the view isn't black"
    );
    assert_eq!(warned() - before, 1, "warned once");
}

/// Path tracing across a 1,024-unit floating-origin rebase still hits the retained scene.
///
/// The sphere and floor stay in `Scene` without being re-submitted when `origin` jumps by
/// 1,024 units. `MeshPass::moved` and `TracedScene::invalidated` invalidate the cached traced
/// scene, rebuild the TLAS or walked BVH in the rebased frame, restart accumulation, and produce
/// the same image as before the rebase.
pub(crate) fn path_traced_scene_follows_a_floating_origin_rebase() {
    const SIZE: u32 = 64;
    const SAMPLES: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.3; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        color: Vec3::splat(3.0),
        ..sun(Vec3::new(-0.4, -1.0, -0.3).normalize(), None)
    }];
    let gray = stores.materials.add(&Material {
        base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        workflow: metallic(0.0, 0.8),
        ..Material::default()
    });
    let orange = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.35, 0.1, 1.0),
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
    let (materials, shaders) = (&stores.materials, &mut stores.shaders);
    let floor = MeshDraw::with_material(square, gray, materials, shaders);
    let ball = MeshDraw::with_material(ball, orange, materials, shaders);
    stores
        .scene
        .set(0, facing_up(12.0, Vec3::new(0.0, -1.0, 0.0)), &floor, 1);
    stores.scene.set(
        1,
        Mat4::from_translation(Vec3::new(0.0, 0.0, 0.0)),
        &ball,
        2,
    );
    let mut draws = Draws::default();
    draws.draw_scene();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.8, 5.0),
        rotation: Quat::from_rotation_x(-0.34),
        projection: Projection::Perspective {
            fov: 0.8,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

    let trace_at = |renderer: &mut Renderer, stores: &mut Stores, origin: DVec3, expect_restart| {
        let frames = SAMPLES + 100;
        for step in 0..frames {
            let data = RenderData {
                origin,
                view_mode: Some(ViewMode::PathTraced {
                    samples: Some(SAMPLES),
                    bounces: TRACED_BOUNCES,
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
            if step == 0 && expect_restart {
                assert_ne!(
                    renderer.path_traced(),
                    Some(SAMPLES),
                    "rebasing the floating origin restarts path accumulation"
                );
            }
            if renderer.path_traced() == Some(SAMPLES) {
                return frame_pixels(renderer);
            }
        }
        panic!(
            "{:?} of {SAMPLES} paths a pixel after {frames} frames at origin {origin}",
            renderer.path_traced()
        );
    };

    let before = trace_at(&mut renderer, &mut stores, DVec3::ZERO, false);
    let center_before = linear_mean(&before, SIZE, [SIZE / 2, SIZE / 2], 4);
    assert!(
        center_before.x > center_before.z * 2.0,
        "pre-rebase center hits the orange sphere: {center_before}"
    );

    // Jump origin by 1,024 units without re-submitting retained scene slots.
    let rebased_origin = DVec3::new(1024.0, 0.0, 0.0);
    let after = trace_at(&mut renderer, &mut stores, rebased_origin, true);
    let center_after = linear_mean(&after, SIZE, [SIZE / 2, SIZE / 2], 4);
    let distance = linear_distance(&before, &after);
    assert!(
        distance < 0.01,
        "rebased path-traced frame differs by {distance:.4} (before {center_before}, after \
         {center_after})"
    );
    let off = (center_after / center_before - 1.0).abs().max_element();
    assert!(
        off < 0.02,
        "rebased center {center_after} diverges from pre-rebase {center_before} by {off:.4}"
    );
}

/// A point light just above a diffuse surface (inside `offset_ray`'s step) and an emitting quad
/// intersecting the surface produce finite, positive light without NaN or +Inf.
pub(crate) fn coincident_light_and_emitter_produce_no_nan() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let floor = Material {
        base_color: Vec4::new(0.6, 0.6, 0.6, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let emitter = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::splat(4.0),
        double_sided: true,
        ..Material::default()
    };
    let [floor, emitter] = [floor, emitter].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let mut draws = Draws::default();
    draws.push_draw(facing_up(8.0, Vec3::ZERO), &floor, 0);
    // Tilted 45 degrees through the floor plane so emitter triangles cross y = 0 with l.z > 0 and
    // facing > 0 right down to zero distance.
    draws.push_draw(
        Mat4::from_rotation_x(FRAC_PI_4) * Mat4::from_scale(Vec3::splat(0.5)),
        &emitter,
        0,
    );
    // Strictly above y = 0 (l.z > 0) yet below `offset_ray`'s 1/65536 step (~1.53e-5), so the
    // shadow-ray zero-length / reversed-direction guard triggers deterministically.
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(0.0, 5.0e-6, 0.0),
        direction: Vec3::NEG_Y,
        color: Vec3::splat(10.0),
        range: Some(5.0),
        shadow_distance: None,
        size: 0.0,
    }];
    let viewpoint = looking_down(Vec3::new(0.0, 3.0, 0.0), 2.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let light = traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        32,
        2,
    );
    let mut sum = Vec3::ZERO;
    for (i, pixel) in light.iter().enumerate() {
        assert!(pixel.is_finite(), "pixel {i} is non-finite: {pixel}");
        assert!(
            pixel.max_element() < 65504.0,
            "pixel {i} clamped to BRIGHTEST (likely NaN/+Inf): {pixel}"
        );
        sum += *pixel;
    }
    let mean = sum / light.len() as f32;
    assert!(
        mean.y > 0.05,
        "expected positive floor illumination beside coincident light/emitter, got {mean}"
    );
    shut_down(renderer);
}

/// A lamp lights a floor by its intensity whatever its size and whatever its bulb is made of.
///
/// A sphere above a surface's horizon lights it as its middle would: the inverse square times the
/// cosine, exactly. So each lamp's floor is held to the light of a point there, by the same BRDF, and
/// to the light KHR_lights_punctual's range leaves of it.
///
/// A white bulb inside the sphere neither shades it nor, as the sphere shines outward alone, gives
/// back more: Cycles' spheres light it from all round ([`Renderer::trace_lights_as_cycles`]), and the
/// floor by nearly half more. A lamp of no size lights nothing from inside its bulb.
pub(crate) fn a_lamp_gives_its_intensity_whatever_its_bulb() {
    const SIZE: u32 = 16;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let matte = |of: f32| Material {
        base_color: Vec4::new(of, of, of, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    let [floor, bulb] = [matte(0.3), matte(1.0)].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let at = Vec3::new(0.0, 1.0, 0.0);
    let mut open = Draws::default();
    open.push_draw(facing_up(6.0, Vec3::ZERO), &floor, 0);
    let mut lamp = Draws::default();
    lamp.push_draw(facing_up(6.0, Vec3::ZERO), &floor, 0);
    // A cube of 0.1 across, its corners 0.087 from its middle.
    let turns = [0.0, 1.0, 2.0, 3.0].map(|quarters| Quat::from_rotation_y(quarters * FRAC_PI_2));
    let ends = [1.0, -1.0].map(|quarters| Quat::from_rotation_x(quarters * FRAC_PI_2));
    for turn in turns.into_iter().chain(ends) {
        let face = Mat4::from_scale_rotation_translation(
            Vec3::new(0.1, 0.1, 1.0),
            turn,
            at + turn * (Vec3::Z * 0.05),
        );
        lamp.push_draw(face, &bulb, 0);
    }
    // The floor beside the lamp, which the view leaves out.
    let viewpoint = looking_down(Vec3::new(1.2, 3.0, 0.0), 0.5, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &lamp);
    let mut mean = |size: f32, range: Option<f32>, draws: &Draws, as_cycles: bool| {
        renderer.trace_lights_as_cycles(as_cycles);
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Point,
            position: at,
            direction: Vec3::NEG_Y,
            color: Vec3::splat(3.0),
            range,
            shadow_distance: None,
            size,
        }];
        let view = (viewport, viewpoint, draws);
        let light = traced_light(&mut renderer, &mut stores, view, 1024, 8);
        light.iter().map(|pixel| pixel.y).sum::<f32>() / light.len() as f32
    };
    let point = mean(0.0, None, &open, false);
    let sphere = mean(0.1, None, &open, false);
    let bulb = mean(0.1, None, &lamp, false);
    let lit_within = mean(0.1, None, &lamp, true);
    let shut_in = mean(0.0, None, &lamp, false);
    let [point_near, sphere_near] = [0.0, 0.1].map(|size| mean(size, Some(2.0), &open, false));
    println!(
        "point {point}, sphere {sphere}, with its bulb {bulb}, lit within {lit_within}, point in \
         its bulb {shut_in}; of a range, point {point_near} and sphere {sphere_near}"
    );
    for (light, of, off) in [
        (sphere, point, 0.002),
        (bulb, point, 0.005),
        (sphere_near, point_near, 0.002),
    ] {
        assert!((light / of - 1.0).abs() < off, "{light} against {of}");
    }
    assert!(point_near < point * 0.9, "the range dims it: {point_near}");
    assert!(
        lit_within > bulb * 1.1,
        "Cycles' lights its bulb: {lit_within}"
    );
    assert!(
        shut_in < point * 1e-3,
        "its bulb shuts a point in: {shut_in}"
    );
    shut_down(renderer);
}

/// A lamp's sphere and a sun's disk stay hidden from the camera behind what leaves its way straight.
///
/// A lamp hangs over a floor, seen from above through two panes of smooth thin glass and a blend.
/// Each pixel shows the floor lit as by a point there. One pane tilts, as the lamp shows in light
/// that parallel panes reflect twice. The sun behind a pane shows nothing. Cycles shows both past its
/// first pane ([`Renderer::trace_lights_as_cycles`]). A pane that reflects a lamp in front of it
/// still shows its sphere, as much as the pane's faces return.
pub(crate) fn a_lamps_sphere_stays_hidden_behind_clear_glass() {
    const SIZE: u32 = 16;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let matte = |of: f32| Material {
        base_color: Vec4::new(of, of, of, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        ..Material::default()
    };
    let clear = Finish::Pane {
        color: Vec3::ONE,
        roughness: 0.0,
        ior: 1.5,
    };
    let gone = Material {
        base_color: Vec4::new(1.0, 1.0, 1.0, 0.0),
        alpha: AlphaMode::Blend,
        ..Material::default()
    };
    let [floor, black, pane, gone] =
        [matte(0.3), matte(0.0), clear.material(), gone].map(|material| {
            let material = stores.materials.add(&material);
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
        });
    let layers = |layers: &[(&MeshDraw, f32)]| {
        let mut draws = Draws::default();
        for &(draw, up) in layers {
            draws.push_draw(facing_up(6.0, Vec3::Y * up), draw, 0);
        }
        draws
    };
    let mut window = layers(&[(&floor, 0.0), (&pane, 2.0), (&gone, 2.1)]);
    let tilted = Mat4::from_translation(Vec3::Y * 2.4) * Mat4::from_rotation_z(0.2);
    window.push_draw(tilted * facing_up(3.0, Vec3::ZERO), &pane, 0);
    let mirror = layers(&[(&black, 0.0), (&pane, 0.5)]);
    let open = layers(&[(&pane, 2.0)]);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = looking_down(Vec3::Y * 4.0, 0.2, 10.0);
    let mut seen = |draws: &Draws, kind: RenderLightKind, size: f32, as_cycles: bool| {
        renderer.trace_lights_as_cycles(as_cycles);
        stores.lights = vec![RenderLight {
            kind,
            position: Vec3::Y,
            direction: Vec3::Y,
            color: Vec3::splat(3.0),
            range: None,
            shadow_distance: None,
            size,
        }];
        settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
        let view = (viewport, viewpoint, draws);
        let light = traced_light(&mut renderer, &mut stores, view, 1024, 8);
        let lights = light.iter().map(|pixel| pixel.y);
        let mean = lights.clone().sum::<f32>() / light.len() as f32;
        [mean, lights.fold(0.0, f32::max)]
    };
    let radius = 0.2;
    let point = seen(&window, RenderLightKind::Point, 0.0, false);
    let lamp = seen(&window, RenderLightKind::Point, radius, false);
    let lamp_in_cycles = seen(&window, RenderLightKind::Point, radius, true);
    let sun = seen(&open, RenderLightKind::Directional, 0.1, false);
    let sun_in_cycles = seen(&open, RenderLightKind::Directional, 0.1, true);
    let mirrored = seen(&mirror, RenderLightKind::Point, radius, false);
    println!(
        "behind panes, the mean and most of a point {point:?}, a lamp {lamp:?}, in Cycles \
         {lamp_in_cycles:?}; a sun {sun:?}, in Cycles {sun_in_cycles:?}; a lamp mirrored \
         {mirrored:?}"
    );
    // The lamp's light that a pane returns to the floor is found by its sphere alone, a hundredth.
    assert!(
        (lamp[0] / point[0] - 1.0).abs() < 0.02,
        "{lamp:?} against {point:?}"
    );
    assert!(lamp[1] < point[0] * 1.5, "{lamp:?} against {point:?}");
    assert_eq!(sun, [0.0; 2], "the sun's disk shows behind a pane");
    let sphere = 3.0 / (PI * radius * radius);
    let sine = math::libm::sinf(0.1);
    let disk = 3.0 / (PI * sine * sine);
    assert!(lamp_in_cycles[0] > sphere * 0.7, "{lamp_in_cycles:?}");
    assert!(sun_in_cycles[0] > disk * 0.7, "{sun_in_cycles:?}");
    // The near face returns a share, and so does the far one, summed.
    let returned = slab_reflects(1.0, 1.5, DVec3::ONE).y as f32 * sphere;
    assert!(
        (mirrored[0] / returned - 1.0).abs() < 0.03,
        "{mirrored:?} against {returned}"
    );
    shut_down(renderer);
}

/// Path-traced views skip raster color, depth, ID, shadow and effect targets when IDs are unused,
/// and still answer picks and render entity outlines through the minimal ID pass (skipping
/// shadows, ambient occlusion and visibility) when requested.
pub(crate) fn path_traced_keeps_picks_and_outline_working() {
    const SIZE: u32 = 64;
    const ENTITY_ID: u64 = 42;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores {
        lights: vec![sun(Vec3::new(0.2, -1.0, -0.3).normalize(), Some(20.0))],
        ambient_occlusion: Some(AmbientOcclusion::default()),
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let gray = Material {
        base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        workflow: metallic(0.0, 0.8),
        ..Material::default()
    };
    let gray = stores.materials.add(&gray);
    let box_draw = MeshDraw::with_material(square, gray, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(
        Mat4::from_scale(Vec3::new(1.5, 1.5, 1.0)),
        &box_draw,
        ENTITY_ID,
    );
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 0.1,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mode = Some(ViewMode::PathTraced {
        samples: Some(4),
        bounces: 2,
    });
    // Without picks or outlines, path tracing skips all raster color/depth/id/shadow/AO targets.
    for _ in 0..3 {
        let data = RenderData {
            view_mode: mode,
            list_images: true,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let names: Vec<&str> = renderer.images().iter().map(|i| i.name).collect();
    for forbidden in [
        "view colors",
        "view depth",
        "view ids",
        "shadow cascade 0",
        "ambient occlusion",
    ] {
        assert!(
            !names.contains(&forbidden),
            "path-traced frame allocated unused raster target {forbidden:?}: {names:?}"
        );
    }
    // With picks requested, the minimal ID pass runs without allocating shadow, AO or visibility
    // targets, and picks answer the cube's entity ID two frames later.
    let picks = [
        PixelPick {
            tag: 1,
            pixel: [SIZE / 2, SIZE / 2],
        },
        PixelPick {
            tag: 2,
            pixel: [4, 4],
        },
    ];
    let mut got_picks = Vec::new();
    let mut saw_ids = false;
    for frame_i in 0..4 {
        let frame_picks: &[PixelPick] = if frame_i == 0 { &picks } else { &[] };
        let data = RenderData {
            view_mode: mode,
            picks: frame_picks,
            list_images: true,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame_i == 0 {
            let names: Vec<&str> = renderer.images().iter().map(|i| i.name).collect();
            saw_ids = names.contains(&"view ids");
            for forbidden in ["shadow cascade 0", "ambient occlusion", "view visibility"] {
                assert!(
                    !names.contains(&forbidden),
                    "ID-only path-traced frame should not allocate {forbidden:?}: {names:?}"
                );
            }
        }
        got_picks.extend_from_slice(renderer.picked());
    }
    assert!(saw_ids, "picks under PathTraced must allocate view ids");
    assert!(
        got_picks.contains(&(1, ENTITY_ID)) && got_picks.contains(&(2, 0)),
        "expected picks [(1, {ENTITY_ID}), (2, 0)], got {got_picks:?}"
    );
    // With an entity outline active, outline pixels show around the cube's edge over the traced
    // view. Square spans 1.5 / 4.0 * 64 = 24 pixels centered at 32 -> [20..44).
    let outline = Outline {
        ids: &[ENTITY_ID],
        color: Vec4::new(1.0, 0.2, 0.0, 1.0),
        width: 3.0,
    };
    let data = RenderData {
        view_mode: mode,
        outline: Some(outline),
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    let edge = pixel_at(&frame, SIZE, [19, SIZE / 2]);
    let bg = pixel_at(&frame, SIZE, [4, 4]);
    assert!(
        edge[0] > 180 && edge[2] < 80,
        "expected orange outline just outside cube edge, got {edge:?}"
    );
    assert!(
        bg[0] < 10 && bg[1] < 10 && bg[2] < 10,
        "expected black background far from cube, got {bg:?}"
    );
    shut_down(renderer);
}

/// Unified next-event estimation (one shadow ray per bounce via WRS over lights, emitters and sky)
/// matches the linear sum of tracing each light class independently.
pub(crate) fn unified_nee_matches_lights_emitters_and_sky_together() {
    const SIZE: u32 = 32;
    const SAMPLES: u32 = 256;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    // Pure Lambertian floor (no specular coat) so every class has a clean diffuse integral.
    let floor = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        workflow: Workflow::SpecularGlossiness {
            specular: Vec3::ZERO,
            glossiness: 0.0,
        },
        ..Material::default()
    };
    let black_quad = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 1.0),
        double_sided: true,
        ..Material::default()
    };
    let [floor, black_quad] = [floor, black_quad].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let lit_quad = black_quad.emitting(Vec3::new(0.2, 4.0, 0.2), &stores.shaders);
    let sky_tex = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.1, 0.2, 0.8]);
    let sky = SkyImage {
        texture: sky_tex,
        luminance: 1.0,
        rotation: 0.0,
    };
    // Angled directional sun that misses the small overhead emitter quad at the center.
    let sun_light = RenderLight {
        color: Vec3::new(2.0, 0.3, 0.2),
        ..sun(Vec3::new(0.6, -0.8, 0.0).normalize(), None)
    };
    let viewpoint = looking_down(Vec3::new(0.0, 3.0, 0.0), 1.5, 10.0);
    let viewport = filling([SIZE, SIZE]);
    let make_draws = |emitting: bool| {
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        // Overhead emitter/occluder offset slightly so camera rays from above see the floor
        // directly while NEE sees the quad.
        let quad = if emitting { &lit_quad } else { &black_quad };
        draws.push_draw(
            Mat4::from_translation(Vec3::new(1.5, 1.8, 0.0))
                * Mat4::from_rotation_x(FRAC_PI_2)
                * Mat4::from_scale(Vec3::new(1.2, 1.2, 1.0)),
            quad,
            0,
        );
        draws
    };
    let mean_of = |renderer: &mut Renderer, stores: &mut Stores, draws: &Draws| {
        settle(renderer, stores, viewport, viewpoint, draws);
        let light = traced_light(renderer, stores, (viewport, viewpoint, draws), SAMPLES, 0);
        let sum: Vec3 = light.iter().copied().sum();
        sum / light.len() as f32
    };
    // Measure each class alone with identical scene geometry (occluder always present).
    let occluder_draws = make_draws(false);
    let emitter_draws = make_draws(true);
    stores.lights = vec![sun_light];
    stores.sky = None;
    let only_sun = mean_of(&mut renderer, &mut stores, &occluder_draws);
    stores.lights.clear();
    stores.sky = Some(sky);
    let only_sky = mean_of(&mut renderer, &mut stores, &occluder_draws);
    stores.sky = None;
    let only_emitter = mean_of(&mut renderer, &mut stores, &emitter_draws);
    // Measure all three classes simultaneously through unified WRS NEE.
    stores.lights = vec![sun_light];
    stores.sky = Some(sky);
    let combined = mean_of(&mut renderer, &mut stores, &emitter_draws);
    let expected = only_sun + only_emitter + only_sky;
    let off = (combined / expected - Vec3::ONE).abs().max_element();
    assert!(
        off < 0.03,
        "unified NEE {combined} strays from sum {expected} (sun={only_sun}, emitter={only_emitter}, sky={only_sky}), {off:.4} off"
    );
    shut_down(renderer);
}

/// The parallel GPU emitter light tree builds deterministically across 1, 513 and 4,096 emitters
/// (spanning single- and multi-workgroup radix sort + Karras wavefront passes) and updates
/// non-uniform emitter weights accurately on a single refit frame (including `emitters_trunk_main`).
pub(crate) fn many_emitters_build_deterministically_and_refit() {
    const SIZE: u32 = 24;
    let make_grid_mesh = |stores: &mut Stores, name: &str, count: u32| {
        let side = (count as f32).sqrt().ceil() as u32;
        let span = 2.0f32;
        let cell = span / side as f32;
        let mut vertices = Vec::with_capacity(count as usize * 3);
        let mut indices = Vec::with_capacity(count as usize * 3);
        for i in 0..count {
            let gx = i % side;
            let gy = i / side;
            let x0 = -span * 0.5 + gx as f32 * cell;
            let z0 = -span * 0.5 + gy as f32 * cell;
            let base = i * 3;
            let tri = [
                Vec3::new(x0, 0.0, z0),
                Vec3::new(x0 + cell * 0.9, 0.0, z0),
                Vec3::new(x0, 0.0, z0 + cell * 0.9),
            ];
            for pos in tri {
                vertices.push(ModelVertex {
                    position: pos,
                    uv: Vec2::ZERO,
                    color: Vec4::ONE,
                    normal: Vec3::NEG_Y,
                    tangent: Vec4::X,
                });
            }
            indices.extend_from_slice(&[base, base + 1, base + 2]);
        }
        let mesh = ModelMesh::pack(name, &vertices, indices, Vec::new()).expect("emitter grid");
        stores.meshes.add_model(name, &mesh).expect("add grid")
    };
    let render_build = |count: u32| -> Option<Vec<Vec3>> {
        let mut renderer = tracing_renderer(SIZE, SIZE)?;
        renderer.read_light(true);
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let grid = make_grid_mesh(&mut stores, &format!("emitters_{count}"), count);
        let floor = stores.materials.add(&Material {
            base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        });
        let emitter_mat = stores.materials.add(&Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            emissive: Vec3::splat(2.0),
            double_sided: true,
            ..Material::default()
        });
        let floor = MeshDraw::with_material(square, floor, &stores.materials, &mut stores.shaders);
        let grid_draw =
            MeshDraw::with_material(grid, emitter_mat, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 2.5, 0.0)),
            &grid_draw,
            1,
        );
        let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 2.0, 10.0);
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let light = traced_light(
            &mut renderer,
            &mut stores,
            (viewport, viewpoint, &draws),
            32,
            0,
        );
        shut_down(renderer);
        Some(light)
    };
    for count in [1u32, 513, 4096] {
        let Some(run_a) = render_build(count) else {
            return;
        };
        let mean_a: Vec3 = run_a.iter().copied().sum::<Vec3>() / run_a.len() as f32;
        assert!(
            mean_a.is_finite() && mean_a.y > 0.02,
            "emitter count {count}: expected positive finite illumination, got {mean_a}"
        );
        if count >= 513 {
            let run_b = render_build(count).expect("second deterministic run");
            assert_eq!(
                run_a, run_b,
                "emitter count {count}: parallel light tree build was not bit-exact deterministic"
            );
        }
    }
    // Non-uniform refit test at 4,096 emitters (`4094` dim grid + `2` beacon quad triangles, so
    // `trunk_count > 0` and `emitters_trunk_main` runs during refit). Turning the beacon from near
    // zero to bright in a single refit frame (before any settled full rebuild can run) must update
    // the tree's importance weights so NEE immediately picks and illuminates from the beacon.
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let grid = make_grid_mesh(&mut stores, "emitters_4094", 4094);
    let floor_mat = stores.materials.add(&Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let dim_mat = stores.materials.add(&Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::splat(0.1),
        double_sided: true,
        ..Material::default()
    });
    let beacon_mat = stores.materials.add(&Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        emissive: Vec3::splat(1.0e-5),
        double_sided: true,
        ..Material::default()
    });
    let floor = MeshDraw::with_material(square, floor_mat, &stores.materials, &mut stores.shaders);
    let grid_draw = MeshDraw::with_material(grid, dim_mat, &stores.materials, &mut stores.shaders);
    let beacon_dim =
        MeshDraw::with_material(square, beacon_mat, &stores.materials, &mut stores.shaders);
    let beacon_bright = beacon_dim.emitting(Vec3::splat(200.0), &stores.shaders);
    let make_draws = |beacon: &MeshDraw| {
        let mut draws = Draws::default();
        draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 3.0, 0.0)),
            &grid_draw,
            1,
        );
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 2.5, 0.0))
                * Mat4::from_rotation_x(FRAC_PI_2)
                * Mat4::from_scale(Vec3::splat(1.5)),
            beacon,
            2,
        );
        draws
    };
    let base_draws = make_draws(&beacon_dim);
    let refit_draws = make_draws(&beacon_bright);
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 2.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &base_draws);
    // Build the initial 4,096-emitter tree with the beacon nearly off (~1e-5).
    let before = traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &base_draws),
        4,
        0,
    );
    let mean_before: Vec3 = before.iter().copied().sum::<Vec3>() / before.len() as f32;
    // Render exactly ONE frame with the brighter beacon: same 4,096 emitters -> refit only, no
    // settled full rebuild can run.
    let refit_frame = RenderData {
        view_mode: Some(ViewMode::PathTraced {
            samples: Some(4),
            bounces: 0,
        }),
        ..stores.data(viewport, viewpoint, &refit_draws)
    };
    render_without_ui(&mut renderer, refit_frame);
    assert!(
        renderer.path_traced().is_some_and(|n| n >= 1),
        "single refit frame traced no samples: {:?}",
        renderer.path_traced()
    );
    let after = light_read(&renderer);
    let mean_after: Vec3 = after.iter().copied().sum::<Vec3>() / after.len() as f32;
    let lit_pixels = after.iter().filter(|p| p.y > 2.0).count();
    assert!(
        mean_before.y < 0.1 && mean_after.y > 5.0 && lit_pixels * 2 > after.len(),
        "4,096-emitter trunk refit did not update beacon importance weights: before={mean_before}, after={mean_after}, lit={lit_pixels}/{}",
        after.len()
    );
    shut_down(renderer);
}

/// Skinned meshes build and refit dynamic BLASes under ray queries so traced geometry follows
/// animated joint poses across frames.
pub(crate) fn path_traced_skinned_mesh_follows_animated_pose() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let rows = [-1.0, -0.5, 0.0, 0.5, 1.0];
    let mut vertices = Vec::new();
    let mut skin = Vec::new();
    for (row, y) in rows.into_iter().enumerate() {
        let weights = match row {
            0 | 1 => [1.0, 0.0, 0.0, 0.0],
            2 => [0.5, 0.5, 0.0, 0.0],
            _ => [0.0, 1.0, 0.0, 0.0],
        };
        for x in [-0.25, 0.25] {
            vertices.push(ModelVertex {
                position: Vec3::new(x, y, 0.0),
                uv: Vec2::ZERO,
                color: Vec4::ONE,
                normal: Vec3::Z,
                tangent: Vec4::X,
            });
            skin.push(SkinVertex::new([0, 1, 0, 0], weights));
        }
    }
    let indices: Vec<u32> = (0..4)
        .flat_map(|row| {
            let at = 2 * row;
            [at, at + 1, at + 3, at + 3, at + 2, at]
        })
        .collect();
    let reach = [Vec3::new(-1.5, -1.5, -0.5), Vec3::new(1.5, 1.5, 0.5)];
    let strip =
        ModelMesh::pack_skinned("traced strip", &vertices, indices, Vec::new(), skin, reach)
            .expect("skinned mesh");
    let mesh = stores
        .meshes
        .add_model("traced strip", &strip)
        .expect("add skinned");
    let orange = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        unlit: true,
        double_sided: true,
        ..Material::default()
    });
    let draw = MeshDraw::with_material(mesh, orange, &stores.materials, &mut stores.shaders);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 3.0,
            near: 0.1,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    let pose_draws = |joint1: Mat4| {
        let mut draws = Draws::default();
        draws.push_draw(Mat4::IDENTITY, &draw, 1);
        draws.skin(mesh, [Mat4::IDENTITY, joint1]);
        draws
    };
    let straight = pose_draws(Mat4::IDENTITY);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &straight);
    let straight_frame = traced(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &straight,
        4,
    );
    // Top of straight strip is at (x=0, y=0.8) -> pixel (32, 15).
    // Bent left by +45 deg puts (0, 0.8) at (-0.566, 0.566) -> pixel (20, 20).
    let top_straight = pixel_at(&straight_frame, SIZE, [32, 15]);
    let left_straight = pixel_at(&straight_frame, SIZE, [20, 20]);
    assert!(
        top_straight[0] > 180 && left_straight[0] < 10,
        "straight skinned pose wrong: top={top_straight:?}, left={left_straight:?}"
    );
    let bent = pose_draws(Mat4::from_rotation_z(FRAC_PI_4));
    let bent_frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &bent, 4);
    let top_bent = pixel_at(&bent_frame, SIZE, [32, 15]);
    let left_bent = pixel_at(&bent_frame, SIZE, [20, 20]);
    assert!(
        left_bent[0] > 180 && top_bent[0] < 10,
        "bent skinned pose did not update dynamic BLAS: top={top_bent:?}, left={left_bent:?}"
    );
    shut_down(renderer);
}

/// A hardware TLAS rebuild deferred on GPU OOM pauses tracing until memory frees.
///
/// Replaces a traced mesh (retiring its BLAS) and grows the instance count past the existing TLAS
/// capacity under a 1-byte headroom cap. Tracing must output black rather than querying the stale
/// TLAS against overwritten hit-table rows or freed BLASes, then recover once memory frees.
pub(crate) fn tlas_oom_after_scene_change_pauses_tracing_and_recovers() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores {
        lights: vec![RenderLight {
            color: Vec3::splat(PI),
            ..sun(Vec3::NEG_Z, None)
        }],
        ..Stores::default()
    };
    let m1 = model_square(&mut stores.meshes);
    let m2 = model_square(&mut stores.meshes);
    let red = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.02, 0.02, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        double_sided: true,
        ..Material::default()
    });
    let green = stores.materials.add(&Material {
        base_color: Vec4::new(0.02, 0.9, 0.02, 1.0),
        workflow: metallic(0.0, 1.0),
        specular: 0.0,
        double_sided: true,
        ..Material::default()
    });
    let red_draw = MeshDraw::with_material(m1, red, &stores.materials, &mut stores.shaders);
    let green_draw = MeshDraw::with_material(m2, green, &stores.materials, &mut stores.shaders);
    let fill = Mat4::from_scale(Vec3::new(4.0, 4.0, 1.0));
    let offscreen = Mat4::from_translation(Vec3::new(100.0, 0.0, 0.0));
    stores.scene.set(0, fill, &red_draw, 1);
    stores.scene.set(1, offscreen, &green_draw, 2);

    let mut draws = Draws::default();
    draws.draw_scene();
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.1,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let trace_frame = |renderer: &mut Renderer, stores: &mut Stores| {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(4),
                bounces: 1,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        assert!(
            renderer.render(data).expect("traced frame"),
            "traced frame should not skip"
        );
    };
    // Warm up with 2 instances so `tlas.room == 2` while hit/instance tables hold 64 rows.
    for _ in 0..4 {
        trace_frame(&mut renderer, &mut stores);
    }
    let initial = frame_pixels(&mut renderer);
    let center = pixel_at(&initial, SIZE, [SIZE / 2, SIZE / 2]);
    assert!(
        center[0] > 180 && center[1] < 60,
        "initial traced scene should be red, got {center:?}"
    );

    // Replace `m1` (retiring its BLAS) and expand to 32 `m2` instances (0 emitters) so
    // `traced_table`, `queried.table`, `emitter_table`, and the emitter tree need zero growth
    // while `build_tlas` must grow past `room == 2` and OOMs.
    stores.scene.remove(0);
    stores.scene.remove(1);
    stores.meshes.remove(m1);
    for slot in 0..32u32 {
        let place = if slot == 0 {
            fill
        } else {
            Mat4::from_translation(Vec3::new(100.0 + slot as f32 * 2.0, 0.0, 0.0))
        };
        stores
            .scene
            .set(slot, place, &green_draw, u64::from(slot) + 10);
    }

    // First OOM frame: must pause tracing (black output) instead of tracing the stale TLAS.
    renderer.limit_memory(1);
    trace_frame(&mut renderer, &mut stores);
    renderer.limit_memory(u64::MAX);
    let paused = frame_pixels(&mut renderer);
    let center = pixel_at(&paused, SIZE, [SIZE / 2, SIZE / 2]);
    assert_eq!(
        center,
        [0, 0, 0, 255],
        "expected black while TLAS rebuild deferred on OOM, got {center:?}"
    );

    // Stay paused across enough frames for `m1`'s retired BLAS to be destroyed by the device.
    renderer.limit_memory(1);
    for _ in 0..4 {
        trace_frame(&mut renderer, &mut stores);
    }
    renderer.limit_memory(u64::MAX);
    let still_paused = frame_pixels(&mut renderer);
    let center = pixel_at(&still_paused, SIZE, [SIZE / 2, SIZE / 2]);
    assert_eq!(
        center,
        [0, 0, 0, 255],
        "expected black across continued TLAS OOM after BLAS retirement, got {center:?}"
    );

    // Once memory frees, the deferred TLAS rebuild succeeds and traces the green `m2` scene.
    for _ in 0..4 {
        trace_frame(&mut renderer, &mut stores);
    }
    let recovered = frame_pixels(&mut renderer);
    let center = pixel_at(&recovered, SIZE, [SIZE / 2, SIZE / 2]);
    assert!(
        center[1] > 180 && center[0] < 60,
        "recovered traced scene should be green, got {center:?}"
    );
    shut_down(renderer);
}
