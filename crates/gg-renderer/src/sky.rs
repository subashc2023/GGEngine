//! The sky: an equirectangular image of the world around, shown behind it and lighting it.
//!
//! Compute passes prefilter it in the first frame that shows an image:
//!
//! - into an unturned cube, each level averaging the one before, which the view's taps of its
//!   specular light sample under TAA (`shaders/shading.slang`'s `sky_lobe`);
//! - from that, Lambert's diffuse light, and GGX's specular at each step of roughness;
//! - once, the split sum's table.
//!
//! Rotating an image sky reuses those cubes and turns world lookup vectors at shade time. Its sun
//! lights once, as [`SkyImage`] says. The [`atmosphere`]'s sky is prefiltered the same way, from a
//! cube its sky table makes without the sun's disk.

use std::f32::consts::PI;
use std::mem::offset_of;
use std::sync::Arc;
use std::thread;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Quat, Vec2, Vec3, from_half, libm, to_degrees};
use gg_core::{Result, label};
use gg_gpu::{
    Blend, ComputePipeline, Device, Format, Frame, Graph, GraphicsDesc, ImageId, Pass, PassId,
    Pipeline, StorageImage, Target,
};
use tracing::{info, warn};

use crate::atmosphere::{self, Lit};
use crate::light::{LUMINANCE, LightSummary};
use crate::{RenderLight, RenderLightKind, Texels, Texture, Viewpoint, codes, parallel, taa};

pub(crate) static PREFILTER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/prefilter.spv"));
static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sky.spv"));

/// The cube's most and fewest texels a side.
///
/// The cube takes a quarter of the sky's width, rounded up to a power of two: about the image's
/// texels across, round its middle. The view draws the sky from its image, so the cube is for
/// prefiltering and for the view's taps of the sky's specular light under TAA. It's capped at 512
/// (about 17 MB).
const MOST_CUBE: u32 = 512;
const LEAST_CUBE: u32 = 8;

/// The cube's most levels: its full chain at [`MOST_CUBE`].
const CUBE_LEVELS: u32 = MOST_CUBE.ilog2() + 1;

// A plan holds a pass per level of a cube up to `MOST_CUBE`'s, so the atmosphere's cube must fit.
const _: () = assert!(atmosphere::CUBE <= MOST_CUBE);

/// The specular light's texels a side at its first level, roughness 0: the cube's side, clamped
/// between [`MIN_SPECULAR`] and [`MOST_SPECULAR`]. Its last level, roughness 1, has
/// [`LEAST_SPECULAR`], so even low-resolution skies get at least 5 roughness levels.
const MOST_SPECULAR: u32 = 256;
const MIN_SPECULAR: u32 = 128;
const LEAST_SPECULAR: u32 = 8;

/// Texels a side of the diffuse light's cube and of the split sum's table.
const IRRADIANCE: u32 = 32;
const TABLE: u32 = 128;

/// Samples per texel of an image sky's specular light and table. The atmosphere's specular light
/// takes [`atmosphere::SAMPLES`]. The diffuse light sums texels instead (`prefilter.slang`'s
/// `irradiance_main`).
const SPECULAR_SAMPLES: u32 = 512;
const TABLE_SAMPLES: u32 = 512;

/// Threads across and down per workgroup: `prefilter.slang`'s `numthreads`.
const GROUP: u32 = 8;

/// Largest finite IEEE-754 half-float value: `BRIGHTEST` in `shaders/common.slang`.
const BRIGHTEST: f32 = 65_504.0;

/// Sun detection thresholds, matching the sky prefiltering contract:
/// - a sun texel must exceed `CONTRAST` times the median luminance of the 6°..12° ring round it;
/// - excess light within `SUN_REACH` (4°) of that texel must hold at least `SUN_SHARE` (10%) of
///   the sky's total light.
const CONTRAST: f32 = 100.0;
const SUN_SHARE: f32 = 0.1;
const SUN_REACH: f32 = 4.0 * PI / 180.0;
const RING_NEAR: f32 = 6.0 * PI / 180.0;
const RING_FAR: f32 = 12.0 * PI / 180.0;

/// Histogram parameters for the 6°..12° ring log2-luminance median: 8 bins per stop from 2^-16 to
/// past `BRIGHTEST`, with bin 0 holding anything darker.
const BINS: usize = 256;
const RING_LOWEST: f32 = -16.0;
const RING_PER_STOP: f32 = 8.0;

/// Tolerances for deciding whether a scene's single directional light agrees with an image sky's
/// detected sun (suppressing `renderer.sky_sun_replaces`).
const AGREE_ANGLE_DEG: f32 = 5.0;
const AGREE_CHROMA_DEG: f32 = 15.0;

/// Cosine and sine of `rotation` about +Y, for turning world directions into the unturned sky cube.
pub(crate) fn turn_vec(rotation: f32) -> [f32; 2] {
    if rotation == 0.0 {
        [1.0, 0.0]
    } else {
        [libm::cosf(rotation), libm::sinf(rotation)]
    }
}

/// An image sky's sun, detected on the CPU at texture load, or by the cooker.
///
/// Carried alongside HDR and BC6H textures so the sky's sun lights on its first showing frame and
/// prefiltering clamps the sun out of the sky cube without GPU scan or readback passes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkySunData {
    /// Unit direction toward the brightest texel, round which prefiltering clamps the sun out.
    pub(crate) peak: Vec3,
    /// Median luminance of the sky 6° to 12° round `peak`, in sky units.
    pub(crate) median: f32,
    /// Unit direction toward the sun, weighted by texel excess over `median`.
    pub(crate) way: Vec3,
    /// Sun illuminance facing `way`, in sky units (lux over sky luminance).
    pub(crate) color: Vec3,
    /// Half the angle the sun's disk spans, in radians: an even disk's as wide as the light in the
    /// image is spread.
    pub(crate) size: f32,
}

impl SkySunData {
    /// How many bytes [`to_bytes`](Self::to_bytes) gives.
    pub const BYTES: usize = 44;

    /// The sun as a cooked sky's file keeps it: its floats in their order, little-endian.
    pub fn to_bytes(&self) -> [u8; Self::BYTES] {
        let ([a, b, c], [d, e, f], [r, g, l]) =
            (self.peak.into(), self.way.into(), self.color.into());
        let floats: [f32; 11] = [a, b, c, self.median, d, e, f, r, g, l, self.size];
        let mut bytes = [0; Self::BYTES];
        for (bytes, float) in bytes.as_chunks_mut().0.iter_mut().zip(floats) {
            *bytes = float.to_le_bytes();
        }
        bytes
    }

    /// The sun [`to_bytes`](Self::to_bytes) gave `bytes` of. `None` for bytes no search gives, as a
    /// file from elsewhere may hold.
    pub fn from_bytes(bytes: &[u8; Self::BYTES]) -> Option<Self> {
        let mut floats = [0.0; 11];
        for (float, bytes) in floats.iter_mut().zip(bytes.as_chunks().0) {
            *float = f32::from_le_bytes(*bytes);
        }
        let [a, b, c, median, d, e, f, r, g, l, size] = floats;
        let sun = Self {
            peak: Vec3::new(a, b, c),
            median,
            way: Vec3::new(d, e, f),
            color: Vec3::new(r, g, l),
            size,
        };
        let sound = sun.peak.is_normalized()
            && sun.way.is_normalized()
            && (0.0..=BRIGHTEST).contains(&median)
            && sun.color.is_finite()
            && sun.color.cmpge(Vec3::ZERO).all()
            && sun.color.max_element() > 0.0
            && (0.0..=SUN_REACH).contains(&size);
        sound.then_some(sun)
    }

    /// The sun as a [`Found`] light, unturned.
    pub(crate) fn found(self) -> Found {
        Found {
            way: self.way,
            color: self.color,
            size: self.size,
        }
    }
}

/// Clamps a channel to `[0.0, BRIGHTEST]`, mapping non-finite values to `0.0`.
#[inline]
fn finite_channel(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, BRIGHTEST)
    } else {
        0.0
    }
}

/// Decodes one `RGBA16F` texel (`8` native-endian bytes) into clamped finite linear RGB.
#[inline]
fn decode_hdr_texel(bytes: [u8; 8]) -> Vec3 {
    let r = finite_channel(from_half(u16::from_ne_bytes([bytes[0], bytes[1]])));
    let g = finite_channel(from_half(u16::from_ne_bytes([bytes[2], bytes[3]])));
    let b = finite_channel(from_half(u16::from_ne_bytes([bytes[4], bytes[5]])));
    Vec3::new(r, g, b)
}

/// Unit direction for equirectangular texel `(x, y)` center, matching `equirect.slang`.
#[inline]
fn texel_way(x: u32, y: u32, width: u32, height: u32) -> Vec3 {
    let across = 2.0 * PI * ((x as f32 + 0.5) / width as f32 - 0.5);
    let down = PI * (y as f32 + 0.5) / height as f32;
    let sin_down = libm::sinf(down);
    Vec3::new(
        sin_down * libm::cosf(across),
        libm::cosf(down),
        sin_down * libm::sinf(across),
    )
}

/// Rows `[first, last)` of an equirectangular image of `height` rows within `reach` radians of
/// `way`.
fn rows_near(way: Vec3, reach: f32, height: u32) -> (u32, u32) {
    let down = libm::acosf(way.y.clamp(-1.0, 1.0));
    let h = height as f32;
    let first = libm::floorf((down - reach) / PI * h).clamp(0.0, h) as u32;
    let last = libm::ceilf((down + reach) / PI * h).clamp(0.0, h) as u32;
    (first, last)
}

/// Columns `(start, count)` wrapping modulo `width` that can lie within `reach` radians of `way`,
/// with a 1-texel margin on each side. Falls back to `(0, width)` near either pole or when the
/// span covers the full image.
fn cols_near(way: Vec3, reach: f32, width: u32) -> (u32, u32) {
    let sin_down = libm::sqrtf(way.x * way.x + way.z * way.z);
    let sin_reach = libm::sinf(reach);
    if sin_down <= sin_reach || width <= 2 {
        return (0, width);
    }
    let ratio = sin_reach / sin_down;
    if ratio >= 0.999 {
        return (0, width);
    }
    let dphi = libm::asinf(ratio);
    let phi = libm::atan2f(way.z, way.x);
    let w_f = width as f32;
    let center_col = (phi / (2.0 * PI) + 0.5) * w_f;
    let half_cols = dphi / (2.0 * PI) * w_f;
    let first = libm::floorf(center_col - half_cols) as i64 - 1;
    let last = libm::ceilf(center_col + half_cols) as i64 + 1;
    let span = last - first;
    let w = i64::from(width);
    if span >= w {
        return (0, width);
    }
    let start = first.rem_euclid(w) as u32;
    (start, span as u32)
}

/// Random-access sampler for level 0 of an HDR or BC6H image, caching the last decoded BC6H block.
enum SkySampler<'a> {
    Hdr {
        pixels: &'a [u8],
        width: usize,
    },
    Bc6h {
        pixels: &'a [u8],
        blocks_x: u32,
        cached_bx: u32,
        cached_by: u32,
        block: [f32; 48],
    },
}

impl SkySampler<'_> {
    #[inline]
    fn sample(&mut self, x: u32, y: u32) -> Vec3 {
        match self {
            Self::Hdr { pixels, width } => {
                let offset = (y as usize * *width + x as usize) * 8;
                let bytes = <[u8; 8]>::try_from(&pixels[offset..offset + 8])
                    .expect("bounds checked in find_sky_sun");
                decode_hdr_texel(bytes)
            }
            Self::Bc6h {
                pixels,
                blocks_x,
                cached_bx,
                cached_by,
                block,
            } => {
                let (bx, by) = (x / 4, y / 4);
                if bx != *cached_bx || by != *cached_by {
                    let offset = (by as usize * *blocks_x as usize + bx as usize) * 16;
                    bcdec_rs::bc6h_float(&pixels[offset..offset + 16], block, 12, false);
                    *cached_bx = bx;
                    *cached_by = by;
                }
                let base = ((y & 3) as usize * 4 + (x & 3) as usize) * 3;
                Vec3::new(
                    finite_channel(block[base]),
                    finite_channel(block[base + 1]),
                    finite_channel(block[base + 2]),
                )
            }
        }
    }
}

/// Finds the sun of an equirectangular HDR or BC6H sky image on the CPU.
///
/// Returns `None` immediately for any format other than [`Texels::Hdr`] or [`Texels::Bc6h`], for
/// empty or truncated images, or when no texel satisfies the sun contrast and light-share rules
/// described on [`SkyImage`].
pub fn find_sky_sun(size: [u32; 2], pixels: &[u8], texels: Texels) -> Option<SkySunData> {
    if !matches!(texels, Texels::Hdr | Texels::Bc6h) {
        return None;
    }
    let [w, h] = size;
    if w == 0 || h == 0 {
        return None;
    }
    let required = match texels {
        Texels::Hdr => u64::from(w).checked_mul(u64::from(h))?.checked_mul(8)?,
        Texels::Bc6h => u64::from(w.div_ceil(4))
            .checked_mul(u64::from(h.div_ceil(4)))?
            .checked_mul(16)?,
        _ => return None,
    };
    if (pixels.len() as u64) < required {
        return None;
    }
    let _zone = gg_core::zone!();

    let per_sine =
        (2.0 * std::f64::consts::PI * std::f64::consts::PI / (f64::from(w) * f64::from(h))) as f32;
    let h_f = h as f32;
    let w_f = w as f32;
    let w64 = u64::from(w);

    // Pass 1: find the brightest texel (first in row-major order on tie) and integrate total sky
    // light over the sphere.
    let mut most = -1.0_f32;
    let mut peak_x = 0_u32;
    let mut peak_y = 0_u32;
    let mut whole = 0.0_f64;

    match texels {
        Texels::Hdr => {
            let row_bytes_len = w as usize * 8;
            for y in 0..h {
                let row_omega = f64::from(per_sine * libm::sinf(PI * (y as f32 + 0.5) / h_f));
                let row_start = y as usize * row_bytes_len;
                let (row_texels, _) = pixels[row_start..row_start + row_bytes_len].as_chunks::<8>();
                for (x, &bytes) in row_texels.iter().enumerate() {
                    let bright = decode_hdr_texel(bytes).dot(LUMINANCE);
                    whole += f64::from(bright) * row_omega;
                    if bright > most {
                        most = bright;
                        peak_x = x as u32;
                        peak_y = y;
                    }
                }
            }
        }
        Texels::Bc6h => {
            let blocks_x = w.div_ceil(4);
            let blocks_y = h.div_ceil(4);
            let mut block_buf = [0.0_f32; 48];
            for by in 0..blocks_y {
                let y0 = by * 4;
                let max_ly = (h - y0).min(4);
                let mut row_omegas = [0.0_f64; 4];
                for (ly, omega) in row_omegas[..max_ly as usize].iter_mut().enumerate() {
                    let y = y0 + ly as u32;
                    *omega = f64::from(per_sine * libm::sinf(PI * (y as f32 + 0.5) / h_f));
                }
                for bx in 0..blocks_x {
                    let x0 = bx * 4;
                    let max_lx = (w - x0).min(4);
                    let offset = (by as usize * blocks_x as usize + bx as usize) * 16;
                    bcdec_rs::bc6h_float(&pixels[offset..offset + 16], &mut block_buf, 12, false);
                    for (ly, &omega) in row_omegas[..max_ly as usize].iter().enumerate() {
                        let y = y0 + ly as u32;
                        for lx in 0..max_lx {
                            let x = x0 + lx;
                            let base = (ly * 4 + lx as usize) * 3;
                            let rgb = Vec3::new(
                                finite_channel(block_buf[base]),
                                finite_channel(block_buf[base + 1]),
                                finite_channel(block_buf[base + 2]),
                            );
                            let bright = rgb.dot(LUMINANCE);
                            whole += f64::from(bright) * omega;
                            if bright > most || (bright == most && (y, x) < (peak_y, peak_x)) {
                                most = bright;
                                peak_x = x;
                                peak_y = y;
                            }
                        }
                    }
                }
            }
        }
        _ => return None,
    }

    let whole = whole as f32;
    if most <= 0.0 || whole <= 0.0 || !whole.is_finite() {
        return None;
    }

    let peak = texel_way(peak_x, peak_y, w, h);
    let mut sampler = match texels {
        Texels::Hdr => SkySampler::Hdr {
            pixels,
            width: w as usize,
        },
        Texels::Bc6h => SkySampler::Bc6h {
            pixels,
            blocks_x: w.div_ceil(4),
            cached_bx: u32::MAX,
            cached_by: u32::MAX,
            block: [0.0; 48],
        },
        _ => return None,
    };

    // Pass 2: build the 6°..12° ring luminance histogram around `peak` and find its median.
    let cos_ring_near = libm::cosf(RING_NEAR);
    let cos_ring_far = libm::cosf(RING_FAR);
    let (r0, r1) = rows_near(peak, RING_FAR, h);
    let (c0, c_count) = cols_near(peak, RING_FAR, w);
    let mut ring = [0u32; BINS];
    let mut ring_count = 0u32;
    for y in r0..r1 {
        let down = PI * (y as f32 + 0.5) / h_f;
        let sin_down = libm::sinf(down);
        let cos_down = libm::cosf(down);
        for k in 0..c_count {
            let sum = u64::from(c0) + u64::from(k);
            let x = if sum < w64 { sum } else { sum - w64 } as u32;
            let across = 2.0 * PI * ((x as f32 + 0.5) / w_f - 0.5);
            let way = Vec3::new(
                sin_down * libm::cosf(across),
                cos_down,
                sin_down * libm::sinf(across),
            );
            let cosine = way.dot(peak);
            if (cos_ring_far..=cos_ring_near).contains(&cosine) {
                let bright = sampler.sample(x, y).dot(LUMINANCE);
                let bin = if bright > 0.0 {
                    let stops = libm::log2f(bright) - RING_LOWEST;
                    (stops * RING_PER_STOP).clamp(0.0, (BINS - 1) as f32) as usize
                } else {
                    0
                };
                ring[bin] += 1;
                ring_count += 1;
            }
        }
    }
    if ring_count == 0 {
        return None;
    }
    let middle = ring_count / 2;
    let mut running = 0u32;
    let mut median = 0.0_f32;
    for (b, &count) in ring.iter().enumerate() {
        running += count;
        if running > middle {
            median = if b == 0 {
                0.0
            } else {
                libm::exp2f(RING_LOWEST + (b as f32 + 0.5) / RING_PER_STOP)
            };
            break;
        }
    }
    if most < CONTRAST * median {
        return None;
    }

    // Pass 3: integrate sun illuminance excess, excess-weighted direction and the excess squared,
    // which tells how wide it's spread, within 4° of `peak`.
    let cos_sun_reach = libm::cosf(SUN_REACH);
    let (r0, r1) = rows_near(peak, SUN_REACH, h);
    let (c0, c_count) = cols_near(peak, SUN_REACH, w);
    let mut added = [0.0_f64; 3];
    let mut weighted = [0.0_f64; 3];
    let (mut excess, mut squared) = (0.0_f64, 0.0_f64);
    for y in r0..r1 {
        let down = PI * (y as f32 + 0.5) / h_f;
        let sin_down = libm::sinf(down);
        let cos_down = libm::cosf(down);
        let omega = per_sine * sin_down;
        for k in 0..c_count {
            let sum = u64::from(c0) + u64::from(k);
            let x = if sum < w64 { sum } else { sum - w64 } as u32;
            let across = 2.0 * PI * ((x as f32 + 0.5) / w_f - 0.5);
            let way = Vec3::new(
                sin_down * libm::cosf(across),
                cos_down,
                sin_down * libm::sinf(across),
            );
            if way.dot(peak) >= cos_sun_reach {
                let rgb = sampler.sample(x, y);
                let bright = rgb.dot(LUMINANCE);
                if bright > median {
                    let excess_scale = f64::from((bright - median) / bright) * f64::from(omega);
                    added[0] += f64::from(rgb.x) * excess_scale;
                    added[1] += f64::from(rgb.y) * excess_scale;
                    added[2] += f64::from(rgb.z) * excess_scale;
                    let weight = f64::from(bright - median) * f64::from(omega);
                    weighted[0] += f64::from(way.x) * weight;
                    weighted[1] += f64::from(way.y) * weight;
                    weighted[2] += f64::from(way.z) * weight;
                    excess += weight;
                    squared += weight * f64::from(bright - median);
                }
            }
        }
    }

    let color = Vec3::new(added[0] as f32, added[1] as f32, added[2] as f32);
    let weighted = Vec3::new(weighted[0] as f32, weighted[1] as f32, weighted[2] as f32);
    if color.dot(LUMINANCE) < SUN_SHARE * whole
        || !color.is_finite()
        || !color.cmpgt(Vec3::ZERO).any()
    {
        return None;
    }
    let way = weighted.try_normalize()?;
    // Over an even disk, the excess's square over its square's integral is the disk's solid angle.
    // A dim glow round the disk weighs little in it, where a mean distance would take it whole.
    let solid = (excess * excess / squared) as f32;
    let size = libm::sqrtf(solid / PI).min(SUN_REACH);
    Some(SkySunData {
        peak,
        median,
        way,
        color,
        size,
    })
}

/// An image sky's sun as found by [`find_sky_sun`]: what it adds over the sky round it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Found {
    /// A unit vector toward it.
    pub(crate) way: Vec3,
    /// Its illuminance facing it, in the sky's units: lux over the sky's luminance.
    pub(crate) color: Vec3,
    /// Half the angle its disk spans, in radians.
    pub(crate) size: f32,
}

impl Found {
    /// The directional light it lights by under a sky whose texel of 1 stands for `luminance`. The
    /// light casts shadows `shadow_distance` ahead, if given.
    pub(crate) fn light(&self, luminance: f32, shadow_distance: Option<f32>) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: -self.way,
            color: self.color * luminance,
            range: None,
            shadow_distance,
            size: self.size,
        }
    }
}

/// Whether the scene's directional lights agree with an image sky's detected `sun` at `luminance`.
///
/// Returns `true` when no directional light is shining, or when a single directional light matches
/// the sky sun within 5° in direction, within 0.5×..=2.0× in illuminance, and within 15° in RGB
/// chromaticity (such as a shadow-proxy directional light paired with the sky). Returns `false`
/// when multiple directional lights are shining or the single light disagrees.
pub(crate) fn light_agrees_with_sun(lights: &LightSummary, sun: Found, luminance: f32) -> bool {
    if lights.shining_directional_count == 0 {
        return true;
    }
    if lights.shining_directional_count != 1 {
        return false;
    }
    let Some(brightest) = lights.brightest_directional else {
        return true;
    };
    let off_deg = to_degrees(libm::acosf(
        (-brightest.direction).dot(sun.way).clamp(-1.0, 1.0),
    ));
    if off_deg > AGREE_ANGLE_DEG {
        return false;
    }
    let sky_lux = sun.color.dot(LUMINANCE) * luminance;
    if !(sky_lux > 0.0
        && sky_lux.is_finite()
        && (0.5 * sky_lux..=2.0 * sky_lux).contains(&brightest.luminance))
    {
        return false;
    }
    let Some(a) = brightest.color.try_normalize() else {
        return false;
    };
    let Some(b) = (sun.color * luminance).try_normalize() else {
        return false;
    };
    let chroma_deg = to_degrees(libm::acosf(a.dot(b).clamp(-1.0, 1.0)));
    chroma_deg <= AGREE_CHROMA_DEG
}

/// Logs an image sky's sun under a sky whose texel of 1 stands for `luminance`.
///
/// Always logs `renderer.sky_sun` once per showing with the sun's illuminance, its color over its
/// greatest channel, its elevation and its angle, or that the sky has none. Warns
/// `renderer.sky_sun_replaces` only when shining directional lights disagree with the detected sun
/// or extra directional lights are present.
pub(crate) fn report(sun: Option<Found>, luminance: f32, lights: &LightSummary) {
    let Some(sun) = sun else {
        info!(
            code = codes::RENDERER_SKY_SUN.as_str(),
            found = false,
            "the image sky has no sun, so it lights by all of itself"
        );
        return;
    };
    let sky_lux = sun.color.dot(LUMINANCE) * luminance;
    let elevation = to_degrees(libm::asinf(sun.way.y.clamp(-1.0, 1.0)));
    let [red, green, blue] = (sun.color / sun.color.max_element()).to_array();
    info!(
        code = codes::RENDERER_SKY_SUN.as_str(),
        found = true,
        lux = sky_lux,
        color = %format_args!("{red:.3} {green:.3} {blue:.3}"),
        elevation,
        angle = to_degrees(2.0 * sun.size),
        "the image sky's sun lights as a light"
    );
    if lights.shining_directional_count > 0
        && !light_agrees_with_sun(lights, sun, luminance)
        && let Some(brightest) = lights.brightest_directional
    {
        let toward = -brightest.direction;
        let off = to_degrees(libm::acosf(toward.dot(sun.way).clamp(-1.0, 1.0)));
        warn!(
            code = codes::RENDERER_SKY_SUN_REPLACES.as_str(),
            lights = lights.shining_directional_count,
            off,
            lux = brightest.luminance,
            sky_lux,
            "directional lights under an image sky give way to its sun"
        );
    }
}

/// The sky a frame shows, as [`RenderData::sky`](crate::RenderData::sky) gives it.
///
/// Its sun lights once, as a light. The sun is what's past the median of the sky 6° to 12° round
/// its brightest texel, within 4° of that texel. There's a sun if that texel is at least 100 times
/// the median, and what's past it is at least a tenth of the sky's light. So the brightest star of
/// a starry sky isn't one, nor a lamp in a bright room. The sky's light leaves the sun out. The sun
/// lights in place of the frame's directional lights from the first frame showing the image,
/// casting shadows as far as the brightest of them would. A sky without a sun, such as an overcast
/// one, lights by all of itself. Paths traced take the sun from the image with the rest of the sky
/// instead, as Cycles does, and leave the light out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkyImage {
    /// Its equirectangular image of the world around.
    ///
    /// The center column is toward +X, a quarter across toward -Z, three quarters toward +Z, and
    /// the top row straight up. Khronos's glTF Sample Renderer and three.js map one the same way.
    /// It's a color texture, of high dynamic range if [`Texels::Hdr`] or
    /// [`Texels::Bc6h`]. The view shows and lights by it as its slot shows it,
    /// not while the slot shows a stand-in.
    pub texture: Texture,
    /// The luminance in cd/m² a texel of 1 stands for. The image's colors are multiplied by it
    /// before exposure, like lit shading multiplies light in lux and candela.
    pub luminance: f32,
    /// How far the image is turned about +Y, in radians, counterclockwise seen from above (+X
    /// toward -Z). Its sun turns with it; rotating an image sky reuses its unturned prefiltered
    /// cubes and rotates lookups at shade time.
    pub rotation: f32,
}

impl SkyImage {
    /// The name of the first field that's a NaN or an infinity, if any.
    ///
    /// Such a sky would show and light black, and prefilter again every frame, so it shows as none.
    pub fn non_finite(&self) -> Option<&'static str> {
        let numbers = [("luminance", self.luminance), ("rotation", self.rotation)];
        (numbers.into_iter()).find_map(|(name, number)| (!number.is_finite()).then_some(name))
    }
}

/// What a frame prefilters the sky's light from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Source {
    /// An image sky, with its texture shown for the `shown`th time, `size` texels across and down,
    /// and its CPU-detected sun, if any.
    Image {
        sky: SkyImage,
        size: [u32; 2],
        shown: u64,
        sun: Option<SkySunData>,
    },
    /// The atmosphere, as the frame lights and sees it.
    Atmosphere(Lit),
}

impl Source {
    /// Whether light prefiltered from `held` stands for this: the same showing of the same image,
    /// at any rotation, or an atmosphere [near](Lit::near) it.
    fn held_by(&self, held: &Source) -> bool {
        match (self, held) {
            (Source::Image { .. }, Source::Image { .. }) => self.showing() == held.showing(),
            (Source::Atmosphere(lit), Source::Atmosphere(was)) => lit.near(was),
            _ => false,
        }
    }

    /// An image sky's texture and how many times its slot has changed image. `None` for the
    /// atmosphere.
    fn showing(&self) -> Option<(u32, u64)> {
        match self {
            Source::Image { sky, shown, .. } => Some((sky.texture.index, *shown)),
            Source::Atmosphere(_) => None,
        }
    }

    /// An image sky's detected sun turned by [`SkyImage::rotation`], or `None` if it has none or
    /// is an atmosphere.
    pub(crate) fn sun(&self) -> Option<Found> {
        let Source::Image { sky, sun, .. } = self else {
            return None;
        };
        let sun = (*sun)?.found();
        let way = if sky.rotation == 0.0 {
            sun.way
        } else {
            Quat::from_rotation_y(sky.rotation) * sun.way
        };
        Some(Found { way, ..sun })
    }

    /// How far the sky is turned about +Y: an image sky's [`SkyImage::rotation`], 0 for the
    /// atmosphere.
    pub(crate) fn turn(&self) -> f32 {
        match self {
            Source::Image { sky, .. } => sky.rotation,
            Source::Atmosphere(_) => 0.0,
        }
    }

    /// The sky texture the view shows: an image sky's, or 0 for the atmosphere, because the view
    /// draws the atmosphere otherwise.
    fn texture(&self) -> u32 {
        match self {
            Source::Image { sky, .. } => sky.texture.index,
            Source::Atmosphere(_) => 0,
        }
    }
}

/// The sky's part of the frame's data: `Frame`'s fields from `sky` on in `shaders/mesh.slang`,
/// field for field. All 0 in a frame without a sky.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct SkyData {
    pub(crate) sky: u32,
    /// The slots of the diffuse and specular light's cubes.
    pub(crate) irradiance: u32,
    pub(crate) specular: u32,
    /// 0 for a frame without a sky.
    pub(crate) specular_levels: u32,
    /// The split sum table's slot.
    pub(crate) brdf: u32,
    /// Like [`SkyImage::luminance`].
    pub(crate) luminance: f32,
}

const _: () = {
    assert!(size_of::<SkyData>() == 24);
    assert!(offset_of!(SkyData, sky) == 0);
    assert!(offset_of!(SkyData, irradiance) == 4);
    assert!(offset_of!(SkyData, specular) == 8);
    assert!(offset_of!(SkyData, specular_levels) == 12);
    assert!(offset_of!(SkyData, brdf) == 16);
    assert!(offset_of!(SkyData, luminance) == 20);
};

/// The sky's light the view's pass shades by: [`SkyData`], the radiance cube's slot and side, and
/// the image sky's rotation cosine and sine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SkyLit {
    pub(crate) data: SkyData,
    pub(crate) radiance: [u32; 2],
    pub(crate) turn: [f32; 2],
}

impl Default for SkyLit {
    fn default() -> Self {
        Self {
            data: SkyData::default(),
            radiance: [0; 2],
            turn: [1.0, 0.0],
        }
    }
}

/// `Push` in `shaders/prefilter.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct PrefilterPush {
    sun_peak: [f32; 3],
    sun_median: f32,
    source_size: [u32; 2],
    source: u32,
    target: u32,
    size: u32,
    roughness: f32,
    samples: u32,
    sun_leaves: u32,
}

const _: () = {
    assert!(size_of::<PrefilterPush>() <= 128);
    assert!(size_of::<PrefilterPush>() == 48);
    assert!(offset_of!(PrefilterPush, sun_peak) == 0);
    assert!(offset_of!(PrefilterPush, sun_median) == 12);
    assert!(offset_of!(PrefilterPush, source_size) == 16);
    assert!(offset_of!(PrefilterPush, source) == 24);
    assert!(offset_of!(PrefilterPush, target) == 28);
    assert!(offset_of!(PrefilterPush, size) == 32);
    assert!(offset_of!(PrefilterPush, roughness) == 36);
    assert!(offset_of!(PrefilterPush, samples) == 40);
    assert!(offset_of!(PrefilterPush, sun_leaves) == 44);
};

/// `Push` in `shaders/sky.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct DrawPush {
    world_from_clip: gg_core::math::Mat4,
    sky: u32,
    scale: f32,
}

const _: () = {
    assert!(size_of::<DrawPush>() <= 128);
    assert!(size_of::<DrawPush>() == 72);
    assert!(offset_of!(DrawPush, world_from_clip) == 0);
    assert!(offset_of!(DrawPush, sky) == 64);
    assert!(offset_of!(DrawPush, scale) == 68);
};

/// The pipelines that prefilter the sky and draw it behind the world.
pub(crate) struct SkyPass {
    cube: ComputePipeline,
    downsample: ComputePipeline,
    irradiance: ComputePipeline,
    specular: ComputePipeline,
    table: ComputePipeline,
    draw: Pipeline,
}

impl SkyPass {
    /// Makes the pipelines, each on a thread of its own: [`parallel`] says why.
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let _zone = gg_core::zone!();
        thread::scope(|scope| {
            let compute = |name, entry| {
                parallel::make(scope, move || {
                    ComputePipeline::new(device, name, PREFILTER, entry)
                })
            };
            let cube = compute("sky cube", c"cube_main");
            let downsample = compute("sky levels", c"downsample_main");
            let irradiance = compute("sky irradiance", c"irradiance_main");
            let specular = compute("sky specular", c"specular_main");
            let table = compute("split sum", c"brdf_main");
            let draw = parallel::make(scope, || {
                Pipeline::graphics(
                    device,
                    &GraphicsDesc {
                        ids_write: true,
                        // Drawn first, at depth 0, which the cleared depth passes. It writes no
                        // depth or motion.
                        ..GraphicsDesc::new(
                            "sky",
                            SPIRV,
                            c"fragment_main",
                            Format::HDR.with_ids().with_motion().with_lit().with_depth(),
                            Blend::Opaque,
                        )
                    },
                )
            });
            Ok(Self {
                cube: cube.made()?,
                downsample: downsample.made()?,
                irradiance: irradiance.made()?,
                specular: specular.made()?,
                table: table.made()?,
                draw: draw.made()?,
            })
        })
    }

    /// Records `plan`'s pass that turns an image sky into the cube's first level, clamping out any
    /// CPU-detected sun. It's the next pass of `frame`'s graph.
    ///
    /// # Panics
    ///
    /// - The plan's sky isn't an image.
    pub(crate) fn image_to_cube(&self, frame: &mut Frame<'_>, plan: &Plan) {
        let Source::Image { sky, sun, .. } = plan.source else {
            panic!("an image sky is turned into a cube, and the plan's isn't one");
        };
        let (sun_peak, sun_median, sun_leaves) = match sun {
            Some(sun) => (sun.peak.to_array(), sun.median, 1),
            None => ([0.0; 3], 0.0, 0),
        };
        let face = plan.cube_face;
        let mut pass = frame.compute(plan.to_cube);
        pass.set_pipeline(&self.cube);
        let push = PrefilterPush {
            sun_peak,
            sun_median,
            source_size: [0; 2],
            source: sky.texture.index,
            target: pass.storage(plan.images[0], 0),
            size: face,
            roughness: 0.0,
            samples: 0,
            sun_leaves,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([face.div_ceil(GROUP), face.div_ceil(GROUP), 6]);
    }

    /// Records `plan`'s passes after the cube's first level, which prefilter the cube into the
    /// plan's light images. They're the next passes of `frame`'s graph.
    pub(crate) fn prefilter(&self, frame: &mut Frame<'_>, plan: &Plan) {
        let groups = |side: u32, layers: u32| [side.div_ceil(GROUP), side.div_ceil(GROUP), layers];
        let [cube, specular, irradiance, table] = plan.images;
        let face = plan.cube_face;
        for (level, &levels) in (1..).zip(plan.levels.iter().flatten()) {
            let mut pass = frame.compute(levels);
            pass.set_pipeline(&self.downsample);
            let size = face >> level;
            let push = PrefilterPush {
                sun_peak: [0.0; 3],
                sun_median: 0.0,
                source_size: [face; 2],
                source: pass.storage(cube, level - 1),
                target: pass.storage(cube, level),
                size,
                roughness: 0.0,
                samples: 0,
                sun_leaves: 0,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(size, 6));
        }
        let mut pass = frame.compute(plan.light);
        let sampled = pass.sampled(cube);
        pass.set_pipeline(&self.specular);
        let last = plan.specular_levels - 1;
        for level in 0..plan.specular_levels {
            let size = plan.specular_face >> level;
            // A step of roughness each, from 0 at the first to 1 at the last.
            let roughness = if last == 0 {
                0.0
            } else {
                level as f32 / last as f32
            };
            let push = PrefilterPush {
                sun_peak: [0.0; 3],
                sun_median: 0.0,
                source_size: [face; 2],
                source: sampled,
                target: pass.storage(specular, level),
                size,
                roughness,
                samples: plan.samples,
                sun_leaves: 0,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(size, 6));
        }
        pass.set_pipeline(&self.irradiance);
        let push = PrefilterPush {
            sun_peak: [0.0; 3],
            sun_median: 0.0,
            source_size: [face; 2],
            source: sampled,
            target: pass.storage(irradiance, 0),
            size: IRRADIANCE,
            roughness: 0.0,
            samples: 0,
            sun_leaves: 0,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(IRRADIANCE, 6));
        drop(pass);
        if let Some(written) = plan.table {
            let mut pass = frame.compute(written);
            pass.set_pipeline(&self.table);
            let push = PrefilterPush {
                sun_peak: [0.0; 3],
                sun_median: 0.0,
                source_size: [0; 2],
                source: 0,
                target: pass.storage(table, 0),
                size: TABLE,
                roughness: 0.0,
                samples: TABLE_SAMPLES,
                sun_leaves: 0,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(TABLE, 1));
        }
    }

    /// Draws `sky` behind everything the pass draws after it, over the whole target.
    ///
    /// Its colors are multiplied by its luminance and `exposure`'s light scale. It's seen from
    /// `viewpoint` at `aspect` (width over height), offset by antialiasing's `jitter` in normalized
    /// coordinates.
    ///
    /// # Panics
    ///
    /// - The pass isn't into an image of [`Format::HDR`] with IDs, motion and a depth image.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        viewpoint: &Viewpoint,
        aspect: f32,
        jitter: Vec2,
        sky: &SkyImage,
        exposure: f32,
    ) {
        pass.begin_label(c"sky");
        pass.set_pipeline(&self.draw);
        let push = DrawPush {
            // Back from where the offset drew each pixel's way, then from the world's ways to the
            // image's.
            world_from_clip: Mat4::from_rotation_y(-sky.rotation)
                * viewpoint.ways_from_clip(aspect)
                * taa::jitter(-jitter),
            sky: sky.texture.index,
            scale: sky.luminance * exposure,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.draw(3, 1);
        pass.end_label();
    }
}

/// What a frame that prefilters the sky runs, as [`SkyLight::plan`] adds it to the graph.
pub(crate) struct Plan {
    source: Source,
    cube_face: u32,
    /// Samples per texel of the specular light.
    samples: u32,
    specular_face: u32,
    specular_levels: u32,
    /// The cube, the specular light, the diffuse light and the table, among the frame's targets.
    images: [ImageId; 4],
    to_cube: PassId,
    /// A pass per level after the cube's first, as many as the cube has. So a frame that
    /// prefilters again, as the atmosphere's sun turns, allocates nothing.
    levels: [Option<PassId>; CUBE_LEVELS as usize - 1],
    /// The light from all around.
    light: PassId,
    /// The table, in the first frame that prefilters.
    table: Option<PassId>,
}

impl Plan {
    /// The images the view's pass samples to light by: the specular light, the diffuse light, the
    /// table and the cube.
    pub(crate) fn sampled(&self) -> [ImageId; 4] {
        let [cube, specular, irradiance, table] = self.images;
        [specular, irradiance, table, cube]
    }

    /// The sky's part of the frame's data for a frame that prefilters as planned. `sampled` gives
    /// the light's sampled indices. A texel of 1 stands for `luminance`.
    pub(crate) fn data(&self, sampled: impl Fn(ImageId) -> u32, luminance: f32) -> SkyLit {
        let [specular, irradiance, table, cube] = self.sampled();
        SkyLit {
            data: SkyData {
                sky: self.source.texture(),
                irradiance: sampled(irradiance),
                specular: sampled(specular),
                specular_levels: self.specular_levels,
                brdf: sampled(table),
                luminance,
            },
            radiance: [sampled(cube), self.cube_face],
            turn: turn_vec(self.source.turn()),
        }
    }

    /// The pass that makes the cube's first level, the cube, and its side.
    pub(crate) fn to_cube(&self) -> (PassId, ImageId, u32) {
        (self.to_cube, self.images[0], self.cube_face)
    }
}

/// Frame targets a [`SkyLight`] takes, from [`SkyLight::plan`]'s `first`.
pub(crate) const TARGETS: usize = 4;

/// The sky's prefiltered light, in storage images.
///
/// Prefiltering frames write the images as targets, and later frames sample them. They're the cube,
/// the light from all around, and the split sum's table, made once.
#[derive(Default)]
pub(crate) struct SkyLight {
    cube: Option<StorageImage>,
    staged_cube: Option<StorageImage>,
    specular: Option<StorageImage>,
    staged_specular: Option<StorageImage>,
    irradiance: Option<StorageImage>,
    staged_irradiance: Option<StorageImage>,
    table: Option<StorageImage>,
    staged_table: Option<StorageImage>,
    tabled: bool,
    /// What the light was prefiltered from, once a frame has prefiltered it.
    from: Option<Source>,
}

impl SkyLight {
    /// Drops the sky's prefiltered images when no sky is shown, keeping the sky-independent split
    /// sum table.
    pub(crate) fn forget(&mut self) {
        self.cube = None;
        self.staged_cube = None;
        self.specular = None;
        self.staged_specular = None;
        self.irradiance = None;
        self.staged_irradiance = None;
        self.staged_table = None;
        self.from = None;
    }

    /// Promotes staged sky images into active slots after `Frames::begin` succeeds.
    pub(crate) fn commit(&mut self) {
        if let Some(cube) = self.staged_cube.take() {
            self.cube = Some(cube);
        }
        if let Some(specular) = self.staged_specular.take() {
            self.specular = Some(specular);
            self.from = None;
        }
        if let Some(irradiance) = self.staged_irradiance.take() {
            self.irradiance = Some(irradiance);
        }
        if let Some(table) = self.staged_table.take() {
            self.table = Some(table);
            self.tabled = false;
        }
    }

    /// Drops staged sky images without disturbing active images or `from`.
    pub(crate) fn rollback(&mut self) {
        self.staged_cube = None;
        self.staged_specular = None;
        self.staged_irradiance = None;
        self.staged_table = None;
    }

    /// Whether the light holds what `source` stands for, as [`Source::held_by`] says.
    pub(crate) fn holds(&self, source: &Source) -> bool {
        (self.from.as_ref()).is_some_and(|held| source.held_by(held))
    }

    /// The sky's part of the frame's data for a frame that doesn't prefilter `source`. A texel of 1
    /// stands for `luminance`. `None` unless the light holds `source` and is left to sample.
    pub(crate) fn data(&self, source: &Source, luminance: f32) -> Option<SkyLit> {
        if !self.holds(source) {
            return None;
        }
        let specular = self.specular.as_ref()?;
        // Without the cube, the view's shading takes the split sum.
        let radiance = (self.cube.as_ref())
            .and_then(|cube| Some([cube.sampled()?, cube.size()[0]]))
            .unwrap_or_default();
        Some(SkyLit {
            data: SkyData {
                sky: source.texture(),
                irradiance: self.irradiance.as_ref()?.sampled()?,
                specular: specular.sampled()?,
                specular_levels: specular.levels(),
                brdf: self.table.as_ref()?.sampled()?,
                luminance,
            },
            radiance,
            turn: turn_vec(source.turn()),
        })
    }

    /// Makes what a frame needs to prefilter `source`, and adds the passes to `graph`.
    ///
    /// The passes' images are the frame's targets from `first` on, in [`SkyLight::targets`]' order:
    ///
    /// - the cube, sized as [`MOST_CUBE`] says, or [`atmosphere::CUBE`] for the atmosphere, with
    ///   its full chain of levels. Its first level's pass samples `sampled`, if given: the
    ///   atmosphere's sky table;
    /// - the specular light, a level per step of roughness;
    /// - the diffuse light;
    /// - the table, if no frame has written it.
    pub(crate) fn plan(
        &mut self,
        device: &Arc<Device>,
        graph: &mut Graph,
        first: usize,
        source: Source,
        sampled: Option<ImageId>,
    ) -> Result<Plan> {
        let _zone = gg_core::zone!();
        let face = match source {
            Source::Image { size, .. } => (size[0] / 4)
                .max(1)
                .next_power_of_two()
                .clamp(LEAST_CUBE, MOST_CUBE),
            Source::Atmosphere(_) => atmosphere::CUBE,
        };
        let samples = match source {
            Source::Image { .. } => SPECULAR_SAMPLES,
            Source::Atmosphere(_) => atmosphere::SAMPLES,
        };
        let cube_levels = face.ilog2() + 1;
        let specular_face = face.clamp(MIN_SPECULAR, MOST_SPECULAR);
        let specular_levels = (specular_face / LEAST_SPECULAR.min(specular_face)).ilog2() + 1;
        let sides = |image: &Option<StorageImage>| image.as_ref().map(StorageImage::size);
        self.rollback();
        let staged = (|| -> Result<()> {
            if sides(&self.cube) != Some([face; 2]) {
                self.staged_cube = Some(StorageImage::new(
                    device,
                    [face; 2],
                    cube_levels,
                    true,
                    "sky cube",
                )?);
            }
            if sides(&self.specular) != Some([specular_face; 2]) {
                self.staged_specular = Some(StorageImage::new(
                    device,
                    [specular_face; 2],
                    specular_levels,
                    true,
                    "sky specular",
                )?);
            }
            if self.irradiance.is_none() {
                self.staged_irradiance = Some(StorageImage::new(
                    device,
                    [IRRADIANCE; 2],
                    1,
                    true,
                    "sky irradiance",
                )?);
            }
            if self.table.is_none() {
                self.staged_table = Some(StorageImage::new(
                    device,
                    [TABLE; 2],
                    1,
                    false,
                    "split sum",
                )?);
            }
            Ok(())
        })();
        if let Err(error) = staged {
            self.rollback();
            return Err(error);
        }
        let images = [0, 1, 2, 3].map(|i| graph.target(first + i));
        let [cube, specular, irradiance, table] = images;
        let to_cube = graph.compute(label!("sky cube")).write(cube);
        let to_cube = match sampled {
            Some(image) => to_cube.sample(image),
            None => to_cube,
        }
        .add();
        let levels = std::array::from_fn(|level| {
            let below = level as u32 + 1 < cube_levels;
            below.then(|| graph.compute(label!("sky levels")).write(cube).add())
        });
        let light = (graph.compute(label!("sky light")))
            .sample(cube)
            .write(specular)
            .write(irradiance)
            .add();
        let table = (!self.tabled || self.staged_table.is_some())
            .then(|| graph.compute(label!("split sum")).write(table).add());
        Ok(Plan {
            source,
            cube_face: face,
            samples,
            specular_face,
            specular_levels,
            images,
            to_cube,
            levels,
            light,
            table,
        })
    }

    /// The images a frame that prefilters takes as targets, in [`SkyLight::plan`]'s order: the
    /// cube, the specular light, the diffuse light and the table.
    ///
    /// # Panics
    ///
    /// - No plan has made them.
    pub(crate) fn targets(&mut self) -> [Target<'_>; TARGETS] {
        let made = "a plan makes the sky's images";
        [
            self.staged_cube
                .as_mut()
                .or(self.cube.as_mut())
                .expect(made),
            self.staged_specular
                .as_mut()
                .or(self.specular.as_mut())
                .expect(made),
            self.staged_irradiance
                .as_mut()
                .or(self.irradiance.as_mut())
                .expect(made),
            self.staged_table
                .as_mut()
                .or(self.table.as_mut())
                .expect(made),
        ]
        .map(Target::Storage)
    }

    /// Notes that a frame has prefiltered by `plan`.
    ///
    /// The cube is kept, up to 17 MB for an image sky and a megabyte for the atmosphere: the view's
    /// taps of the sky's specular light sample it, and frames prefilter the atmosphere again from it
    /// as its sun turns.
    pub(crate) fn prefiltered(&mut self, plan: &Plan) {
        self.from = Some(plan.source);
        self.tabled |= plan.table.is_some();
    }
}

/// Tracks which image sky showing has already logged its sun report.
#[derive(Default)]
pub(crate) struct SkySun {
    /// `(texture.index, shown)` of the last image sky showing reported.
    reported: Option<(u32, u64)>,
}

impl SkySun {
    /// Logs an image sky's sun once per `(texture.index, shown)` showing, ignoring rotation
    /// changes. Does nothing for an atmosphere.
    pub(crate) fn report_once(&mut self, source: &Source, luminance: f32, lights: &LightSummary) {
        let Some(showing) = source.showing() else {
            return;
        };
        if self.reported == Some(showing) {
            return;
        }
        self.reported = Some(showing);
        report(source.sun(), luminance, lights);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gg_core::math::to_half;

    use super::*;

    fn hdr_pixels(size: [u32; 2], texel: impl Fn(u32, u32) -> [f32; 3]) -> Vec<u8> {
        let mut pixels = Vec::with_capacity(size[0] as usize * size[1] as usize * 8);
        for y in 0..size[1] {
            for x in 0..size[0] {
                let [r, g, b] = texel(x, y);
                for channel in [r, g, b, 1.0] {
                    pixels.extend(to_half(channel).to_ne_bytes());
                }
            }
        }
        pixels
    }

    /// Packs a constant-color unsigned BC6H mode-11 block from 10-bit endpoints `[r, g, b]`.
    fn bc6h_solid(endpoints: [u16; 3]) -> [u8; 16] {
        let [r, g, b] = endpoints.map(u128::from);
        (3 | r << 5 | g << 15 | b << 25 | r << 35 | g << 45 | b << 55).to_le_bytes()
    }

    /// An image's sun is as wide as its disk, whatever dim glow is round it. A sun of one texel is
    /// as wide as the texel.
    #[test]
    fn an_image_suns_size_is_its_disks() {
        let size = [1024, 512];
        let sun = texel_way(300, 150, size[0], size[1]);
        for half in [1.0_f32, 1.8] {
            let sky = hdr_pixels(size, |x, y| {
                let off = to_degrees(libm::acosf(
                    texel_way(x, y, size[0], size[1]).dot(sun).clamp(-1.0, 1.0),
                ));
                [if off < half {
                    5000.0
                } else if off < 4.0 {
                    5.0
                } else {
                    0.1
                }; 3]
            });
            let found = find_sky_sun(size, &sky, Texels::Hdr).expect("a sun");
            let found = to_degrees(found.size);
            assert!(
                (found / half - 1.0).abs() < 0.05,
                "{found} for {half} degrees"
            );
        }
        let sky = hdr_pixels(size, |x, y| {
            [if [x, y] == [300, 256] { 50_000.0 } else { 0.1 }; 3]
        });
        let found = find_sky_sun(size, &sky, Texels::Hdr).expect("a sun");
        // A disk of the texel's area.
        let texel = 2.0 * PI / size[0] as f32;
        let expected = texel / libm::sqrtf(PI);
        assert!((found.size / expected - 1.0).abs() < 0.01, "{}", found.size);
    }

    #[test]
    fn cpu_find_sky_sun_matches_analytic_sun_hdr_and_bc6h() {
        // Non-HDR/BC6H formats, zero sizes, and truncated slices return None immediately.
        assert_eq!(find_sky_sun([4, 4], &[0; 64], Texels::Data), None);
        assert_eq!(find_sky_sun([0, 4], &[], Texels::Hdr), None);
        assert_eq!(find_sky_sun([4, 0], &[], Texels::Bc6h), None);
        assert_eq!(find_sky_sun([4, 4], &[0; 16], Texels::Hdr), None);
        assert_eq!(find_sky_sun([8, 4], &[0; 16], Texels::Bc6h), None);

        // 1. Analytic sunny HDR sky (single sun texel at [256, 40]).
        let size = [512, 256];
        let sun_xy = [256_u32, 40_u32];
        let sun_rgb = Vec3::new(6260.0, 5600.0, 4800.0);
        let bg = [0.1_f32; 3];
        let hdr = hdr_pixels(size, |x, y| {
            if [x, y] == sun_xy {
                sun_rgb.to_array()
            } else {
                bg
            }
        });
        let found = find_sky_sun(size, &hdr, Texels::Hdr).expect("sunny HDR sky has a sun");
        let expected_way = texel_way(sun_xy[0], sun_xy[1], size[0], size[1]);
        let angle_deg = to_degrees(libm::acosf(found.way.dot(expected_way).clamp(-1.0, 1.0)));
        assert!(angle_deg < 0.01, "direction differed by {angle_deg}°");
        assert!(
            found.peak.distance(expected_way) < 1e-5,
            "peak {:?} != {:?}",
            found.peak,
            expected_way
        );
        let down = PI * (sun_xy[1] as f32 + 0.5) / size[1] as f32;
        let omega = 2.0 * PI * PI / (size[0] * size[1]) as f32 * libm::sinf(down);
        let expected_bin = ((libm::log2f(0.1) - RING_LOWEST) * RING_PER_STOP) as usize;
        let expected_median =
            libm::exp2f(RING_LOWEST + (expected_bin as f32 + 0.5) / RING_PER_STOP);
        assert!(
            (found.median - expected_median).abs() <= 1e-6,
            "median {} != {expected_median}",
            found.median
        );
        let sun_lum = sun_rgb.dot(LUMINANCE);
        let expected_color = sun_rgb * ((sun_lum - expected_median) / sun_lum) * omega;
        for c in 0..3 {
            let rel = (found.color[c] - expected_color[c]).abs() / expected_color[c];
            assert!(
                rel < 1e-3,
                "channel {c}: got {}, expected {}",
                found.color[c],
                expected_color[c]
            );
        }

        // 2. Seam (x = 0) and near-pole (y = 4) suns wrap and fall back cleanly.
        for (label, xy, val) in [
            ("seam", [0_u32, 32_u32], 8192.0_f32),
            ("pole", [256_u32, 4_u32], 49_152.0_f32),
        ] {
            let sky = hdr_pixels(size, |x, y| if [x, y] == xy { [val; 3] } else { bg });
            let sun = find_sky_sun(size, &sky, Texels::Hdr).expect(label);
            let want = texel_way(xy[0], xy[1], size[0], size[1]);
            let off = to_degrees(libm::acosf(sun.way.dot(want).clamp(-1.0, 1.0)));
            assert!(off < 0.1, "{label}: off by {off}°");
        }

        // 3. Overcast / bright cloud (20x contrast < 100x) -> None.
        let cloud = hdr_pixels(size, |x, y| {
            if (248..264).contains(&x) && (56..72).contains(&y) {
                if [x, y] == [256, 64] {
                    [2.0; 3]
                } else {
                    [1.9; 3]
                }
            } else {
                bg
            }
        });
        assert_eq!(find_sky_sun(size, &cloud, Texels::Hdr), None);

        // 4. Starry sky (< 10% total light share per star) -> None.
        let starry = hdr_pixels(size, |x, y| {
            if x.is_multiple_of(32) && y.is_multiple_of(32) && (32..=224).contains(&y) {
                [0.1; 3]
            } else {
                [0.0; 3]
            }
        });
        assert_eq!(find_sky_sun(size, &starry, Texels::Hdr), None);

        // 5. NaN / +Inf / -Inf texels never produce a bogus sun or poison a valid sun.
        let mut corrupt = hdr_pixels(size, |_, _| bg);
        let write_raw = |buf: &mut [u8], x: u32, y: u32, rgb: [f32; 3]| {
            let offset = (y as usize * size[0] as usize + x as usize) * 8;
            for (i, channel) in [rgb[0], rgb[1], rgb[2], 1.0].into_iter().enumerate() {
                buf[offset + i * 2..offset + i * 2 + 2]
                    .copy_from_slice(&to_half(channel).to_ne_bytes());
            }
        };
        write_raw(&mut corrupt, 10, 10, [f32::NAN; 3]);
        write_raw(&mut corrupt, 20, 10, [f32::INFINITY; 3]);
        write_raw(&mut corrupt, 30, 10, [f32::NEG_INFINITY; 3]);
        assert_eq!(find_sky_sun(size, &corrupt, Texels::Hdr), None);

        let mut sunny_with_nan = hdr.clone();
        write_raw(&mut sunny_with_nan, 10, 10, [f32::NAN; 3]);
        write_raw(&mut sunny_with_nan, 20, 10, [f32::INFINITY; 3]);
        let clean = find_sky_sun(size, &sunny_with_nan, Texels::Hdr).expect("true sun survives");
        assert!(clean.way.is_finite() && clean.color.is_finite());
        assert!(to_degrees(libm::acosf(clean.way.dot(expected_way).clamp(-1.0, 1.0))) < 0.01);

        // 6. BC6H block image: 512x256 (128x64 blocks) with one bright 4x4 sun block at (64, 10).
        let sky_ep = [383_u16, 383, 383];
        let sun_ep = [892_u16, 880, 860];
        let sky_block = bc6h_solid(sky_ep);
        let sun_block = bc6h_solid(sun_ep);
        let (bx_count, by_count) = (size[0].div_ceil(4), size[1].div_ceil(4));
        let (sun_bx, sun_by) = (64_u32, 10_u32);
        let mut bc6h = Vec::with_capacity((bx_count * by_count * 16) as usize);
        for by in 0..by_count {
            for bx in 0..bx_count {
                if bx == sun_bx && by == sun_by {
                    bc6h.extend_from_slice(&sun_block);
                } else {
                    bc6h.extend_from_slice(&sky_block);
                }
            }
        }
        let bc6h_sun = find_sky_sun(size, &bc6h, Texels::Bc6h).expect("sunny BC6H sky has a sun");

        // Analytic reference from the exact 10-bit unsigned mode-11 decoded colors.
        let decode_ep = |ep: [u16; 3]| Vec3::from_array(ep.map(|e| from_half(31 * e + 15)));
        let bg_rgb = decode_ep(sky_ep);
        let blk_rgb = decode_ep(sun_ep);
        let bg_bin = ((libm::log2f(bg_rgb.dot(LUMINANCE)) - RING_LOWEST) * RING_PER_STOP) as usize;
        let ref_median = libm::exp2f(RING_LOWEST + (bg_bin as f32 + 0.5) / RING_PER_STOP);
        let blk_lum = blk_rgb.dot(LUMINANCE);
        let mut ref_color = Vec3::ZERO;
        let mut ref_way = Vec3::ZERO;
        for ly in 0..4_u32 {
            let y = sun_by * 4 + ly;
            let down = PI * (y as f32 + 0.5) / size[1] as f32;
            let omega = 2.0 * PI * PI / (size[0] * size[1]) as f32 * libm::sinf(down);
            for lx in 0..4_u32 {
                let x = sun_bx * 4 + lx;
                let way = texel_way(x, y, size[0], size[1]);
                ref_color += blk_rgb * ((blk_lum - ref_median) / blk_lum) * omega;
                ref_way += way * ((blk_lum - ref_median) * omega);
            }
        }
        let ref_way = ref_way.normalize();
        let bc6h_off = to_degrees(libm::acosf(bc6h_sun.way.dot(ref_way).clamp(-1.0, 1.0)));
        assert!(bc6h_off < 0.5, "BC6H sun direction off by {bc6h_off}°");
        assert!(
            (bc6h_sun.median - ref_median).abs() <= 1e-3,
            "BC6H median {} != {ref_median}",
            bc6h_sun.median
        );
        for c in 0..3 {
            let rel = (bc6h_sun.color[c] - ref_color[c]).abs() / ref_color[c];
            assert!(
                rel < 0.02,
                "BC6H channel {c}: got {}, expected {}",
                bc6h_sun.color[c],
                ref_color[c]
            );
        }
    }

    #[derive(Default)]
    struct CodeVisit {
        code: String,
    }

    impl tracing::field::Visit for CodeVisit {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "code" {
                value.clone_into(&mut self.code);
            }
        }

        fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
    }

    struct CodeCounts {
        sky_sun: AtomicUsize,
        replaces: AtomicUsize,
    }

    impl tracing::Subscriber for CodeCounts {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut visit = CodeVisit::default();
            event.record(&mut visit);
            if visit.code == codes::RENDERER_SKY_SUN.as_str() {
                self.sky_sun.fetch_add(1, Ordering::Relaxed);
            } else if visit.code == codes::RENDERER_SKY_SUN_REPLACES.as_str() {
                self.replaces.fetch_add(1, Ordering::Relaxed);
            }
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn sky_sun_agreement_warns_only_on_disagreement() {
        let luminance = 100_000.0_f32;
        let sun = Found {
            way: Vec3::new(0.6, 0.8, 0.0).normalize(),
            color: Vec3::new(1.0, 0.95, 0.85),
            size: 0.005,
        };
        let sky_color = sun.color * luminance;
        let sky_lux = sky_color.dot(LUMINANCE);
        let dir_light = |direction: Vec3, color: Vec3, shadow_distance| RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction,
            color,
            range: None,
            shadow_distance,
            size: 0.0,
        };

        // 1. 0 directional lights -> agrees.
        let point = RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::Y,
            direction: Vec3::NEG_Y,
            color: Vec3::splat(50.0),
            range: Some(10.0),
            shadow_distance: None,
            size: 0.0,
        };
        let zero = LightSummary::scan(&[point]);
        assert!(light_agrees_with_sun(&zero, sun, luminance));

        // 2. 1 agreeing directional light (e.g. shadow proxy with shadow_distance: Some(100.0)).
        let agreeing_light = dir_light(-sun.way, sky_color, Some(100.0));
        let agreeing = LightSummary::scan(&[agreeing_light]);
        assert!(light_agrees_with_sun(&agreeing, sun, luminance));
        let slight_offset = Quat::from_rotation_z(gg_core::math::to_radians(4.0)) * (-sun.way);
        let near_agreeing =
            LightSummary::scan(&[dir_light(slight_offset, sky_color * 1.9, Some(100.0))]);
        assert!(light_agrees_with_sun(&near_agreeing, sun, luminance));

        // 3. 1 directional light off by 10° -> disagrees.
        let off_dir = Quat::from_rotation_z(gg_core::math::to_radians(10.0)) * (-sun.way);
        let off_angle = LightSummary::scan(&[dir_light(off_dir, sky_color, Some(100.0))]);
        assert!(!light_agrees_with_sun(&off_angle, sun, luminance));

        // 4. 1 directional light 3x brighter or 0.25x dimmer -> disagrees.
        let too_bright = LightSummary::scan(&[dir_light(-sun.way, sky_color * 3.0, Some(100.0))]);
        assert!(!light_agrees_with_sun(&too_bright, sun, luminance));
        let too_dim = LightSummary::scan(&[dir_light(-sun.way, sky_color * 0.25, Some(100.0))]);
        assert!(!light_agrees_with_sun(&too_dim, sun, luminance));

        // 5. 1 directional light with wrong chromaticity (blue vs warm white) at matching lux -> disagrees.
        let blue = Vec3::new(0.2, 0.3, 1.0);
        let blue_matched = blue * (sky_lux / blue.dot(LUMINANCE));
        let wrong_color = LightSummary::scan(&[dir_light(-sun.way, blue_matched, Some(100.0))]);
        assert!(!light_agrees_with_sun(&wrong_color, sun, luminance));

        // 6. 2 directional lights even when the brightest agrees -> disagrees.
        let second = dir_light(Vec3::NEG_Y, sky_color * 0.1, None);
        let two_lights = LightSummary::scan(&[agreeing_light, second]);
        assert!(!light_agrees_with_sun(&two_lights, sun, luminance));

        // Verify `report` and `SkySun::report_once` emit `renderer.sky_sun` once per showing
        // (ignoring rotation) and `renderer.sky_sun_replaces` only on disagreement.
        let counts = Arc::new(CodeCounts {
            sky_sun: AtomicUsize::new(0),
            replaces: AtomicUsize::new(0),
        });
        let _other = tracing::subscriber::set_default(tracing::subscriber::NoSubscriber::new());
        let _counts = tracing::subscriber::set_default(Arc::clone(&counts));

        let data = SkySunData {
            peak: sun.way,
            median: 0.1,
            way: sun.way,
            color: sun.color,
            size: sun.size,
        };
        let make_source = |shown: u64, rotation: f32| Source::Image {
            sky: SkyImage {
                texture: Texture { index: 1 },
                luminance,
                rotation,
            },
            size: [512, 256],
            shown,
            sun: Some(data),
        };
        let mut reporter = SkySun::default();
        // Showing 1 with agreeing light: 1 sky_sun info, 0 replaces warnings.
        reporter.report_once(&make_source(1, 0.0), luminance, &agreeing);
        // Rotating same showing logs nothing again.
        reporter.report_once(&make_source(1, 0.7), luminance, &off_angle);
        assert_eq!(counts.sky_sun.load(Ordering::Relaxed), 1);
        assert_eq!(counts.replaces.load(Ordering::Relaxed), 0);

        // Showing 2 with disagreeing light: 1 more sky_sun info, 1 replaces warning.
        reporter.report_once(&make_source(2, 0.0), luminance, &off_angle);
        assert_eq!(counts.sky_sun.load(Ordering::Relaxed), 2);
        assert_eq!(counts.replaces.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn source_held_by_ignores_image_rotation() {
        let make = |index: u32, shown: u64, rotation: f32| Source::Image {
            sky: SkyImage {
                texture: Texture { index },
                luminance: 1.0,
                rotation,
            },
            size: [128, 64],
            shown,
            sun: None,
        };
        let base = make(1, 1, 0.0);
        assert!(make(1, 1, 1.25).held_by(&base));
        assert!(make(1, 1, -2.5).held_by(&base));
        assert!(!make(2, 1, 0.0).held_by(&base));
        assert!(!make(1, 2, 0.0).held_by(&base));
        assert_eq!(turn_vec(0.0), [1.0, 0.0]);
        assert_eq!(turn_vec(-0.0), [1.0, 0.0]);
        let quarter = turn_vec(std::f32::consts::FRAC_PI_2);
        assert!(quarter[0].abs() < 1e-6 && (quarter[1] - 1.0).abs() < 1e-6);
        assert_eq!(SkyLit::default().turn, [1.0, 0.0]);
    }

    #[test]
    fn sky_light_forget_clears_sky_state_and_keeps_table_flag() {
        let source = Source::Image {
            sky: SkyImage {
                texture: Texture { index: 1 },
                luminance: 1.0,
                rotation: 0.0,
            },
            size: [64, 32],
            shown: 1,
            sun: None,
        };
        let mut light = SkyLight {
            tabled: true,
            from: Some(source),
            ..SkyLight::default()
        };
        assert!(light.holds(&source));
        light.forget();
        assert!(!light.holds(&source));
        assert!(light.cube.is_none());
        assert!(light.specular.is_none());
        assert!(light.irradiance.is_none());
        assert!(light.from.is_none());
        assert!(light.tabled);
    }
}
