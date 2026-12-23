//! Smooth noise, and patterns that divide space into pieces with gaps between.

use gg_core::math::{IVec3, UVec3, Vec3, lowbias32};

use crate::shape::Axis;

/// Smooth noise from about -1 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Noise {
    /// Bumps a metre.
    pub scale: f32,
    /// How many times it's laid over itself, each half as strong and twice as fine.
    pub octaves: u32,
    /// Another number gives other bumps.
    pub seed: u32,
    /// The metres after which it repeats, each way, for tiles and strips.
    pub period: Option<f32>,
    /// How many times longer its bumps are along an axis: wood's grain, brushed metal.
    pub drawn: Option<(Axis, f32)>,
}

impl Default for Noise {
    fn default() -> Self {
        Self {
            scale: 6.0,
            octaves: 3,
            seed: 0,
            period: None,
            drawn: None,
        }
    }
}

impl Noise {
    /// The noise at `p`.
    pub fn at(&self, p: Vec3) -> f32 {
        // What each axis is shortened by.
        let drawn = match self.drawn {
            Some((axis, times)) => Vec3::ONE - axis.unit() * (1.0 - 1.0 / times),
            None => Vec3::ONE,
        };
        let (mut total, mut whole, mut share, mut scale) = (0.0, 0.0, 1.0, self.scale);
        for octave in 0..self.octaves {
            let (scaled, around) = match self.period {
                Some(period) => {
                    let around = nearest(drawn * scale * period).max(Vec3::ONE);
                    (around / period, Some(around))
                }
                None => (drawn * scale, None),
            };
            let seed = self.seed.wrapping_add(octave.wrapping_mul(101));
            total += share * lattice(p * scaled, seed, around);
            whole += share;
            share *= 0.5;
            scale *= 2.0;
        }
        // Gradient noise seldom passes 0.7.
        (total / whole.max(1e-6) * 1.5).clamp(-1.0, 1.0)
    }
}

/// The whole numbers below `p`'s, by the CPU's own rounding.
#[inline(always)]
fn floor(p: Vec3) -> Vec3 {
    Vec3::new(p.x.floor(), p.y.floor(), p.z.floor())
}

/// `v`'s nearest whole numbers, halves up.
#[inline(always)]
fn nearest(v: Vec3) -> Vec3 {
    floor(v + 0.5)
}

/// Gradient noise, each axis repeating after `around` whole numbers.
fn lattice(p: Vec3, seed: u32, around: Option<Vec3>) -> f32 {
    let whole = floor(p);
    let part = p - whole;
    let ease = part * part * part * (part * (part * 6.0 - 15.0) + 10.0);
    let (first, next) = match around {
        Some(around) => {
            let first = whole - around * floor(whole / around);
            let next = first + 1.0;
            let wrap = |at: f32, around: f32| if at >= around { 0.0 } else { at };
            let next = Vec3::new(
                wrap(next.x, around.x),
                wrap(next.y, around.y),
                wrap(next.z, around.z),
            );
            (first, next)
        }
        None => (whole, whole + 1.0),
    };
    let ends = [first.as_ivec3().as_uvec3(), next.as_ivec3().as_uvec3()];
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    // As `hash` does, each part of it taken once.
    let (own, last) = (lowbias32(seed), seed.rotate_left(7));
    let mut across = [0.0; 2];
    for (z, across) in across.iter_mut().enumerate() {
        let by_z = lowbias32(ends[z].z ^ own);
        let mut along = [0.0; 2];
        for (y, along) in along.iter_mut().enumerate() {
            let by_y = lowbias32(ends[y].y ^ by_z);
            let corner = |x: usize| {
                let hash = lowbias32(ends[x].x ^ by_y) ^ last;
                let away = part - Vec3::new(x as f32, y as f32, z as f32);
                // One of the twelve ways to a cube's edges.
                let (u, v) = match hash % 3 {
                    0 => (away.x, away.y),
                    1 => (away.y, away.z),
                    _ => (away.z, away.x),
                };
                let sign = |bit: u32, value: f32| if hash & bit == 0 { value } else { -value };
                sign(1 << 16, u) + sign(1 << 17, v)
            };
            *along = mix(corner(0), corner(1), ease.x);
        }
        *across = mix(along[0], along[1], ease.y);
    }
    mix(across[0], across[1], ease.z)
}

/// A number for a whole place, the same on every machine.
fn hash(at: IVec3, seed: u32) -> u32 {
    let at: UVec3 = at.as_uvec3();
    let mixed = lowbias32(at.x ^ lowbias32(at.y ^ lowbias32(at.z ^ lowbias32(seed))));
    mixed ^ seed.rotate_left(7)
}

/// Such a number as a share from 0 to 1.
fn share(at: IVec3, seed: u32) -> f32 {
    (hash(at, seed) >> 8) as f32 / 16_777_216.0
}

/// Pieces that fill space, with gaps between: bricks, planks, cobbles, scales, stripes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pattern {
    pub pieces: Pieces,
    /// The metres between two gaps' middles that a gap takes.
    pub gap: f32,
    pub seed: u32,
    /// How it repeats, for a set's pieces.
    pub(crate) repeats: Option<Repeats>,
}

/// What a pattern's pieces are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pieces {
    /// Blocks of a size, each course shifted half a block from the one below. Courses rise along an
    /// axis: z unless given.
    Blocks { size: Vec3, up: Option<Axis> },
    /// Uneven pieces about so many metres across, as cobbles, cracked earth and hide have.
    Cells(f32),
    /// Bands along an axis, each piece and its gap so many metres.
    Bands(Axis, f32),
}

/// How a pattern repeats.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Repeats {
    /// The metres after which it does, each way.
    period: f32,
    /// The way it isn't divided, if any.
    through: Option<Axis>,
}

/// How many pieces of `size` fill `period`, and their size then.
fn fitted(size: Vec3, period: f32) -> (IVec3, Vec3) {
    let count = nearest(Vec3::splat(period) / size).max(Vec3::ONE);
    (count.as_ivec3(), Vec3::splat(period) / count)
}

impl Pattern {
    pub fn new(pieces: Pieces, gap: f32, seed: u32) -> Self {
        Self {
            pieces,
            gap,
            seed,
            repeats: None,
        }
    }

    /// The same, repeating every `period` metres unless it does already: its pieces sized so that a
    /// whole number fill that. Blocks' courses rise along `up` where they don't say. No gap lies across
    /// `through`.
    pub(crate) fn repeating(&self, period: f32, up: Axis, through: Option<Axis>) -> Self {
        let repeats = self.repeats.or(Some(Repeats { period, through }));
        let pieces = match self.pieces {
            Pieces::Blocks { size, up: None } => Pieces::Blocks { size, up: Some(up) },
            pieces => pieces,
        };
        Self {
            pieces,
            repeats,
            ..*self
        }
    }

    /// How deep in a gap `p` is, 0 to 1, and a share from 0 to 1 that's the piece's own.
    ///
    /// `out` is the way out of the surface there. A block's gap that lies along the surface, as one
    /// just under a wall's face does, isn't seen as one.
    pub fn at(&self, p: Vec3, out: Vec3) -> (f32, f32) {
        let period = self.repeats.map(|repeats| repeats.period);
        let through = self.repeats.and_then(|repeats| repeats.through);
        let around = |at: IVec3, count: Option<IVec3>| match count {
            Some(count) => at.rem_euclid(count),
            None => at,
        };
        let (edge, own) = match self.pieces {
            Pieces::Blocks { size, up } => {
                let up = up.unwrap_or(Axis::Z);
                let rise = up.unit();
                let (count, size) = match period {
                    Some(period) => {
                        // Two courses make a round, so they come in pairs, or there's one.
                        let courses = period / size.dot(rise);
                        let courses = match courses < 1.5 {
                            true => 1.0,
                            false => (courses / 2.0).round().max(1.0) * 2.0,
                        };
                        let size = size + rise * (period / courses - size.dot(rise));
                        let (count, size) = fitted(size, period);
                        (Some(count), size)
                    }
                    None => (None, size),
                };
                // Tops lie at round numbers, where a repeating pattern has no gap.
                let lift = if period.is_some() { 0.5 } else { 0.0 };
                let course = (p.dot(rise) / size.dot(rise) + lift).floor();
                let odd =
                    course as i32 & 1 != 0 && count.is_none_or(|c| c.as_vec3().dot(rise) > 1.0);
                let shift = if odd { 0.5 } else { 0.0 };
                let q = p / size + (Vec3::ONE - rise) * shift + rise * lift;
                let at = floor(q);
                let part = (q - at) * size;
                let mut edges = part.min(size - part);
                if let Some(through) = through {
                    edges += through.unit() * 1e3;
                }
                for (edge, out) in [
                    (&mut edges.x, out.x),
                    (&mut edges.y, out.y),
                    (&mut edges.z, out.z),
                ] {
                    if out.abs() > ALONG {
                        *edge += 1e3;
                    }
                }
                let at = at.as_ivec3();
                let at = match through {
                    Some(through) => at * (IVec3::ONE - through.unit().as_ivec3()),
                    None => at,
                };
                (edges.min_element(), share(around(at, count), self.seed))
            }
            Pieces::Cells(size) => {
                let (count, size) = match period {
                    Some(period) => {
                        let (count, size) = fitted(Vec3::splat(size), period);
                        (Some(count), size.x)
                    }
                    None => (None, size),
                };
                let q = p / size;
                let q = match through {
                    // Cut through their middles, so none is told by a corner of it.
                    Some(through) => q - through.unit() * (q.dot(through.unit()) - 0.5),
                    None => q,
                };
                let (edge, at) = cells(q, self.seed, count);
                (edge * size, share(around(at, count), self.seed ^ 0x5bd1))
            }
            Pieces::Bands(axis, width) => {
                let (count, width) = match period {
                    Some(period) => {
                        let (count, size) = fitted(Vec3::splat(width), period);
                        (Some(count), size.x)
                    }
                    None => (None, width),
                };
                let along = p.dot(axis.unit()) / width;
                let at = along.floor();
                let part = (along - at) * width;
                let at = around(IVec3::splat(at as i32), count);
                (part.min(width - part), share(at, 3 ^ self.seed))
            }
        };
        // A gap is as wide as asked, its sides sloping over half of it.
        let t = (1.0 - edge / (self.gap / 2.0).max(1e-6)).clamp(0.0, 1.0);
        ((t * 2.0).min(1.0), own)
    }
}

/// The cosine past which a surface lies along a block's side.
const ALONG: f32 = 0.8;

/// How far `p` is from the edge of its cell, of cells about 1 across that repeat after `count` of
/// them, and the cell.
fn cells(p: Vec3, seed: u32, count: Option<IVec3>) -> (f32, IVec3) {
    let base = floor(p).as_ivec3();
    let middle = |at: IVec3| {
        let own = match count {
            Some(count) => {
                let (at, count) = (at.as_vec3(), count.as_vec3());
                (at - count * floor(at / count)).as_ivec3()
            }
            None => at,
        };
        // Ten bits of one number for each way.
        let bits = hash(own, seed);
        let part = |shift: u32| (bits >> shift & 1023) as f32 / 1023.0;
        at.as_vec3() + 0.1 + Vec3::new(part(0), part(10), part(20)) * 0.8
    };
    let around =
        |of: IVec3| (0..27).map(move |at| of + IVec3::new(at % 3 - 1, at / 3 % 3 - 1, at / 9 - 1));
    let mut middles = [Vec3::ZERO; 27];
    let (mut near, mut own) = (f32::INFINITY, base);
    for (at, held) in around(base).zip(&mut middles) {
        *held = middle(at);
        let away = (*held - p).length_squared();
        if away < near {
            (near, own) = (away, at);
        }
    }
    let mine = middle(own);
    let mut edge = f32::INFINITY;
    let mut meet = |other: Vec3| {
        let way = other - mine;
        let long = way.length_squared();
        // The distance to the plane halfway between them. Its own middle has none.
        if long > 1e-6 {
            edge = edge.min(((mine + other) / 2.0 - p).dot(way) / long.sqrt());
        }
    };
    middles.into_iter().for_each(&mut meet);
    for at in around(own) {
        if (at - base).abs().max_element() > 1 {
            meet(middle(at));
        }
    }
    (edge.max(0.0), own)
}
