//! A shape's distances: at many points at once, and what of it matters in a block of space.

use std::sync::Arc;

use gg_core::math::{Vec2, Vec3, libm};

use crate::finish::Layer;
use crate::noise::{Pattern, Pieces};
use crate::shape::{self, Kind, Shape, Solid};

/// Points as three runs of numbers, which the compiler reads several at a time.
#[derive(Clone, Debug, Default)]
pub(crate) struct Points {
    pub(crate) x: Vec<f32>,
    pub(crate) y: Vec<f32>,
    pub(crate) z: Vec<f32>,
}

impl Points {
    pub(crate) fn clear(&mut self) {
        self.x.clear();
        self.y.clear();
        self.z.clear();
    }

    pub(crate) fn push(&mut self, p: Vec3) {
        self.x.push(p.x);
        self.y.push(p.y);
        self.z.push(p.z);
    }

    pub(crate) fn len(&self) -> usize {
        self.x.len()
    }

    /// `out[i] = f(point i)`.
    #[inline(always)]
    fn each(&self, out: &mut [f32], f: impl Fn(Vec3) -> f32) {
        for (((x, y), z), out) in self.x.iter().zip(&self.y).zip(&self.z).zip(out) {
            *out = f(Vec3::new(*x, *y, *z));
        }
    }

    fn moved(&self, into: &mut Self, f: impl Fn(Vec3) -> Vec3) {
        into.clear();
        for ((x, y), z) in self.x.iter().zip(&self.y).zip(&self.z) {
            into.push(f(Vec3::new(*x, *y, *z)));
        }
    }
}

/// Room for the numbers between, kept from block to block.
#[derive(Debug, Default)]
pub(crate) struct Spare {
    numbers: Vec<Vec<f32>>,
    points: Vec<Points>,
    /// How far from a shape's surface its fine detail stops mattering: the mesh's step and a little,
    /// and whatever the shapes made of it move its surface by.
    pub(crate) band: f32,
}

impl Spare {
    fn numbers(&mut self, count: usize) -> Vec<f32> {
        let mut numbers = self.numbers.pop().unwrap_or_default();
        numbers.clear();
        numbers.resize(count, 0.0);
        numbers
    }
}

impl Shape {
    /// How far past a point its paint asks its distances, in metres, or 0 where none does.
    pub(crate) fn asks(&self) -> f32 {
        match &self.0.kind {
            Kind::Solid(..) => 0.0,
            Kind::Any(shapes) => shapes
                .iter()
                .fold(0.0, |most, shape| most.max(shape.asks())),
            Kind::Join(a, b, _) | Kind::Cut(a, b, _) | Kind::Meet(a, b, _) => {
                a.asks().max(b.asks())
            }
            Kind::Place(a, place) => a.asks() * place.scale,
            Kind::Layer(a, layer) => match &**layer {
                Layer::Settled { reach, .. } => a.asks() + reach.abs(),
                _ => a.asks(),
            },
            Kind::Grow(a, _)
            | Kind::Shell(a, _)
            | Kind::Twist(a, ..)
            | Kind::Bumpy(a, ..)
            | Kind::Warp(a, ..)
            | Kind::Carved(a, ..) => a.asks(),
        }
    }

    /// The distance at each of `points`, into `out`.
    pub(crate) fn fill(&self, points: &Points, out: &mut [f32], spare: &mut Spare) {
        match &self.0.kind {
            Kind::Solid(solid, _) => fill(solid, points, out),
            Kind::Any(shapes) if shapes.is_empty() => out.fill(f32::INFINITY),
            Kind::Any(shapes) => {
                let mut other = spare.numbers(points.len());
                for (at, shape) in shapes.iter().enumerate() {
                    if at == 0 {
                        shape.fill(points, out, spare);
                        continue;
                    }
                    shape.fill(points, &mut other, spare);
                    for (d, other) in out.iter_mut().zip(&other) {
                        *d = least(*d, *other);
                    }
                }
                spare.numbers.push(other);
            }
            Kind::Join(a, b, reach) => {
                two(a, b, points, out, spare, *reach, |a, b| join(a, b, *reach))
            }
            Kind::Cut(a, b, reach) => two(a, b, points, out, spare, *reach, |a, b| {
                -join(-a, b, *reach)
            }),
            Kind::Meet(a, b, reach) => two(a, b, points, out, spare, *reach, |a, b| {
                -join(-a, -b, *reach)
            }),
            Kind::Grow(a, by) => {
                a.within(by.abs(), points, out, spare);
                out.iter_mut().for_each(|d| *d -= by);
            }
            Kind::Shell(a, thick) => {
                a.within(*thick, points, out, spare);
                out.iter_mut().for_each(|d| *d = shell(*d, *thick));
            }
            Kind::Place(a, place) => {
                let mut there = spare.points.pop().unwrap_or_default();
                points.moved(&mut there, |p| place.back * (p - place.offset));
                let band = spare.band;
                spare.band = band / place.scale;
                a.fill(&there, out, spare);
                spare.band = band;
                spare.points.push(there);
                if place.scale != 1.0 {
                    out.iter_mut().for_each(|d| *d *= place.scale);
                }
            }
            Kind::Twist(a, about, rate) => {
                let mut there = spare.points.pop().unwrap_or_default();
                points.moved(&mut there, |p| untwist(p, *about, *rate));
                a.fill(&there, out, spare);
                spare.points.push(there);
            }
            Kind::Bumpy(a, noise, amount) => {
                a.within(amount.abs(), points, out, spare);
                let band = spare.band + amount.abs();
                detail(points, out, band, |p| amount * noise.at(p));
            }
            Kind::Warp(a, noise, amount) => {
                let mut there = spare.points.pop().unwrap_or_default();
                points.moved(&mut there, |p| noise.shift(p, *amount));
                a.within(amount.abs(), &there, out, spare);
                spare.points.push(there);
            }
            Kind::Carved(a, pattern, deep) => {
                a.within(*deep, points, out, spare);
                let band = spare.band + deep;
                detail(points, out, band, |p| deep * a.gap(pattern, p));
            }
            Kind::Layer(a, _) => a.fill(points, out, spare),
        }
    }

    /// Like [`fill`](Self::fill), for a shape whose surface something moves by up to `by`.
    fn within(&self, by: f32, points: &Points, out: &mut [f32], spare: &mut Spare) {
        spare.band += by;
        self.fill(points, out, spare);
        spare.band -= by;
    }

    /// How deep in a gap of `pattern` over its surface `p` is, 0 to 1.
    fn gap(&self, pattern: &Pattern, p: Vec3) -> f32 {
        if pattern.is_within(p) {
            return 0.0;
        }
        let deep = pattern.at(p, Vec3::ZERO).0;
        if deep <= 0.0 || pattern.above || !matches!(pattern.pieces, Pieces::Blocks { .. }) {
            return deep;
        }
        // Only a block's gap is told apart by the way the surface faces.
        pattern.at(p, self.out(p, 0.002)).0
    }

    /// The way out of its surface near `p`, by distances `away` apart.
    pub(crate) fn out(&self, p: Vec3, away: f32) -> Vec3 {
        let slope = TAPS
            .iter()
            .fold(Vec3::ZERO, |sum, tap| sum + *tap * self.at(p + *tap * away));
        slope.normalize_or(Vec3::Z)
    }

    /// The distance at `p`.
    pub(crate) fn at(&self, p: Vec3) -> f32 {
        match &self.0.kind {
            Kind::Solid(solid, _) => solid.at(p),
            Kind::Any(shapes) => shapes.iter().fold(f32::INFINITY, |d, s| least(d, s.at(p))),
            Kind::Join(a, b, reach) => join(a.at(p), b.at(p), *reach),
            Kind::Cut(a, b, reach) => -join(-a.at(p), b.at(p), *reach),
            Kind::Meet(a, b, reach) => -join(-a.at(p), -b.at(p), *reach),
            Kind::Grow(a, by) => a.at(p) - by,
            Kind::Shell(a, thick) => shell(a.at(p), *thick),
            Kind::Place(a, place) => a.at(place.back * (p - place.offset)) * place.scale,
            Kind::Twist(a, about, rate) => a.at(untwist(p, *about, *rate)),
            Kind::Bumpy(a, noise, amount) => a.at(p) + amount * noise.at(p),
            Kind::Warp(a, noise, amount) => a.at(noise.shift(p, *amount)),
            Kind::Carved(a, pattern, deep) => a.at(p) + deep * a.gap(pattern, p),
            Kind::Layer(a, _) => a.at(p),
        }
    }

    /// As much of the shape as gives its distances within `reach` of `p`, and the least and most of
    /// them.
    ///
    /// A shape no point there is nearest is left out, so a block of a large model asks a few
    /// solids. The bounds are never tighter than the truth.
    pub(crate) fn near(&self, p: Vec3, reach: f32) -> (Self, f32, f32) {
        self.near_by(p, reach, false)
    }

    /// Like [`near`](Self::near), and with `paint`, as [`above`](crate::above) asks it: less the spots
    /// that show nowhere there and what of the others is far off, with patterns' gaps wherever they are.
    pub(crate) fn near_by(&self, p: Vec3, reach: f32, paint: bool) -> (Self, f32, f32) {
        let same = |kind: Kind| self.with(kind);
        match &self.0.kind {
            Kind::Solid(solid, line) => {
                let (low, high) = solid.between(p, reach);
                let Solid::Tube(limbs) = solid else {
                    return (self.clone(), low, high);
                };
                let mut kept = limbs.clone();
                kept.retain(|limb| shape::limb_between(p, limb, reach).0 <= high);
                if kept.len() == limbs.len() {
                    return (self.clone(), low, high);
                }
                (same(Kind::Solid(Solid::Tube(kept), *line)), low, high)
            }
            Kind::Any(shapes) => {
                let mut found = Vec::with_capacity(shapes.len());
                let (mut low, mut high) = (f32::INFINITY, f32::INFINITY);
                for shape in shapes {
                    // Its box is a quick bound for one far off.
                    let (from, to) = shape.bounds();
                    let away = shape::long((from - p).max(p - to).max(Vec3::ZERO)) - reach;
                    if away > high {
                        continue;
                    }
                    let near = shape.near_by(p, reach, paint);
                    low = low.min(near.1);
                    high = high.min(near.2);
                    found.push(near);
                }
                found.retain(|near| near.1 <= high);
                if found.len() == 1 {
                    return (found.swap_remove(0).0, low, high);
                }
                let kept = found.into_iter().map(|near| near.0).collect();
                (same(Kind::Any(kept)), low, high)
            }
            Kind::Join(a, b, melt) => {
                let (a, b) = (a.near_by(p, reach, paint), b.near_by(p, reach, paint));
                let (low, high) = (a.1.min(b.1) - melt / 4.0, a.2.min(b.2));
                if b.1 - a.2 > *melt {
                    return (a.0, a.1, a.2);
                }
                if a.1 - b.2 > *melt {
                    return (b.0, b.1, b.2);
                }
                (same(Kind::Join(a.0, b.0, *melt)), low, high)
            }
            Kind::Cut(a, b, melt) => {
                let (a, b) = (a.near_by(p, reach, paint), b.near_by(p, reach, paint));
                if a.1 + b.1 > *melt {
                    return a;
                }
                let (low, high) = (a.1.max(-b.2), a.2.max(-b.1) + melt / 4.0);
                (same(Kind::Cut(a.0, b.0, *melt)), low, high)
            }
            Kind::Meet(a, b, melt) => {
                let (a, b) = (a.near_by(p, reach, paint), b.near_by(p, reach, paint));
                let (low, high) = (a.1.max(b.1), a.2.max(b.2) + melt / 4.0);
                // One that's never outermost still says how the other is painted, so both stay.
                (same(Kind::Meet(a.0, b.0, *melt)), low, high)
            }
            Kind::Grow(a, by) => {
                let (a, low, high) = a.near_by(p, reach, paint);
                (same(Kind::Grow(a, *by)), low - by, high - by)
            }
            Kind::Shell(a, thick) => {
                let (a, low, high) = a.near_by(p, reach, paint);
                let ends = [shell(low, *thick), shell(high, *thick)];
                let least = if low <= -thick / 2.0 && high >= -thick / 2.0 {
                    -thick / 2.0
                } else {
                    ends[0].min(ends[1])
                };
                let most = ends[0].max(ends[1]);
                (same(Kind::Shell(a, *thick)), least, most)
            }
            Kind::Place(a, place) => {
                let there = place.back * (p - place.offset);
                let (a, low, high) = a.near_by(there, reach / place.scale, paint);
                let scale = place.scale;
                (same(Kind::Place(a, *place)), low * scale, high * scale)
            }
            Kind::Twist(a, about, rate) => {
                // Points as far out as the block reaches turn past each other as they rise.
                let out = (p.truncate() - *about).length() + reach;
                let steep = (1.0 + (rate * out) * (rate * out)).sqrt() + (rate * out).abs();
                let (a, low, high) = a.near_by(untwist(p, *about, *rate), reach * steep, paint);
                (same(Kind::Twist(a, *about, *rate)), low, high)
            }
            Kind::Bumpy(a, noise, amount) => {
                let (a, low, high) = a.near_by(p, reach, paint);
                let by = amount.abs();
                (same(Kind::Bumpy(a, *noise, *amount)), low - by, high + by)
            }
            Kind::Warp(a, noise, amount) => {
                // A block's points go no farther apart than it's strained, nor than its shift.
                let reach = reach + (amount.abs() * 2.0 * 1.74).min(reach * noise.strain(*amount));
                let (a, low, high) = a.near_by(noise.shift(p, *amount), reach, paint);
                (same(Kind::Warp(a, *noise, *amount)), low, high)
            }
            Kind::Carved(a, pattern, deep) => {
                let (a, low, high) = a.near_by(p, reach, paint);
                let above = pattern.above || paint;
                let pattern = Pattern { above, ..*pattern };
                (same(Kind::Carved(a, pattern, *deep)), low, high + deep)
            }
            Kind::Layer(a, layer) => {
                let (a, low, high) = a.near_by(p, reach, paint);
                if paint && let Layer::Spot { shape, coat, soft } = &**layer {
                    let (shape, away, _) = shape.near_by(p, reach, false);
                    if away > soft / 2.0 {
                        return (a, low, high);
                    }
                    let layer = Layer::Spot {
                        shape,
                        coat: *coat,
                        soft: *soft,
                    };
                    return (same(Kind::Layer(a, Arc::new(layer))), low, high);
                }
                (same(Kind::Layer(a, layer.clone())), low, high)
            }
        }
    }
}

/// Four ways that give a slope from four distances.
pub(crate) const TAPS: [Vec3; 4] = [
    Vec3::new(0.577_35, -0.577_35, -0.577_35),
    Vec3::new(-0.577_35, -0.577_35, 0.577_35),
    Vec3::new(-0.577_35, 0.577_35, -0.577_35),
    Vec3::new(0.577_35, 0.577_35, 0.577_35),
];

#[inline(always)]
fn least(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

/// The lesser of two distances, melted together where they're within `reach` of each other.
#[inline(always)]
pub(crate) fn join(a: f32, b: f32, reach: f32) -> f32 {
    if reach <= 0.0 {
        return least(a, b);
    }
    let near = (reach - (a - b).abs()).max(0.0) / reach;
    least(a, b) - near * near * reach / 4.0
}

#[inline(always)]
fn shell(d: f32, thick: f32) -> f32 {
    (d + thick / 2.0).abs() - thick / 2.0
}

pub(crate) fn untwist(p: Vec3, about: Vec2, rate: f32) -> Vec3 {
    let (sin, cos) = libm::sincosf(p.z * rate);
    let (x, y) = (p.x - about.x, p.y - about.y);
    Vec3::new(
        about.x + x * cos + y * sin,
        about.y + y * cos - x * sin,
        p.z,
    )
}

fn two(
    a: &Shape,
    b: &Shape,
    points: &Points,
    out: &mut [f32],
    spare: &mut Spare,
    reach: f32,
    f: impl Fn(f32, f32) -> f32,
) {
    // A blend moves a surface by up to a quarter of its reach.
    a.within(reach / 4.0, points, out, spare);
    let mut other = spare.numbers(points.len());
    b.within(reach / 4.0, points, &mut other, spare);
    for (d, other) in out.iter_mut().zip(&other) {
        *d = f(*d, *other);
    }
    spare.numbers.push(other);
}

/// Adds `f` where a surface is within `band`, as nothing sees fine detail elsewhere.
fn detail(points: &Points, out: &mut [f32], band: f32, f: impl Fn(Vec3) -> f32) {
    for (((x, y), z), out) in points.x.iter().zip(&points.y).zip(&points.z).zip(out) {
        if out.abs() <= band {
            *out += f(Vec3::new(*x, *y, *z));
        }
    }
}

fn fill(solid: &Solid, points: &Points, out: &mut [f32]) {
    match solid {
        Solid::Sphere { at, radius } => points.each(out, |p| shape::long(p - *at) - radius),
        Solid::Ellipsoid { at, radii } => {
            points.each(out, |p| shape::ellipsoid(p - *at, *radii));
        }
        Solid::Block { at, half, rounded } => {
            points.each(out, |p| shape::block(p - *at, *half, *rounded));
        }
        Solid::Tube(limbs) => {
            out.fill(f32::INFINITY);
            for limb in limbs {
                let each = points.x.iter().zip(&points.y).zip(&points.z).zip(&mut *out);
                for (((x, y), z), d) in each {
                    *d = least(*d, shape::limb(Vec3::new(*x, *y, *z), limb));
                }
            }
        }
        Solid::Cylinder {
            a,
            b,
            radii,
            rounded,
        } => points.each(out, |p| shape::cylinder(p, *a, *b, *radii, *rounded)),
        Solid::Torus {
            at,
            radius,
            thick,
            axis,
        } => points.each(out, |p| shape::torus(p - *at, *radius, *thick, *axis)),
        Solid::Faceted(faceted) => points.each(out, |p| faceted.away(p - faceted.at)),
        Solid::Lathe { .. } | Solid::Sided(_) | Solid::Slab { .. } | Solid::Lot(..) => {
            points.each(out, |p| solid.at(p));
        }
    }
}
