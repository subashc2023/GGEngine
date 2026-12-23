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

    pub(crate) fn get(&self, at: usize) -> Vec3 {
        Vec3::new(self.x[at], self.y[at], self.z[at])
    }

    /// `out[i] = f(point i)`.
    #[inline(always)]
    fn each(&self, out: &mut [f32], f: impl Fn(Vec3) -> f32) {
        for (((x, y), z), out) in self.x.iter().zip(&self.y).zip(&self.z).zip(out) {
            *out = f(Vec3::new(*x, *y, *z));
        }
    }

    /// Makes room for `count` points, whose places are then to be set.
    pub(crate) fn resize(&mut self, count: usize) {
        for along in [&mut self.x, &mut self.y, &mut self.z] {
            along.resize(count, 0.0);
        }
    }

    #[inline(always)]
    fn moved(&self, into: &mut Self, f: impl Fn(Vec3) -> Vec3) {
        into.resize(self.len());
        let to = into.x.iter_mut().zip(&mut into.y).zip(&mut into.z);
        for (((x, y), z), ((to_x, to_y), to_z)) in self.x.iter().zip(&self.y).zip(&self.z).zip(to) {
            let to = f(Vec3::new(*x, *y, *z));
            (*to_x, *to_y, *to_z) = (to.x, to.y, to.z);
        }
    }
}

/// Room for the numbers between, kept from block to block.
#[derive(Debug, Default)]
pub(crate) struct Spare {
    numbers: Vec<Vec<f32>>,
    points: Vec<Points>,
    /// The least and most of the distances asked for as they are. Those past an end may come without
    /// a shape's fine detail, but past the same end.
    ///
    /// Each shape gives those under it the band in which theirs tell in its own.
    pub(crate) band: Band,
}

/// The least and most of the distances that matter.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Band {
    pub(crate) low: f32,
    pub(crate) high: f32,
}

impl Band {
    /// Within `by` metres of the surface.
    pub(crate) fn round(by: f32) -> Self {
        Self { low: -by, high: by }
    }

    /// That of the distances `under` below its own to `over` above them.
    fn wider(self, under: f32, over: f32) -> Self {
        Self {
            low: self.low - under,
            high: self.high + over,
        }
    }

    /// That of the distances below 0 where its own are above.
    fn turned(self) -> Self {
        Self {
            low: -self.high,
            high: -self.low,
        }
    }

    fn holds(self, d: f32) -> bool {
        self.low <= d && d <= self.high
    }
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
            Kind::Any(shapes) | Kind::Join(shapes, _) => shapes
                .iter()
                .fold(0.0, |most, shape| most.max(shape.asks())),
            Kind::Cut(a, b, _) | Kind::Meet(a, b, _) => a.asks().max(b.asks()),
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
            Kind::Join(shapes, reach) => {
                // Those that melt there are as far as the whole or up to a reach farther.
                let band = spare.band.wider(0.0, *reach);
                match &shapes[..] {
                    [a, b] => two([(a, band), (b, band)], points, out, spare, |a, b| {
                        join(a, b, *reach)
                    }),
                    _ => several(shapes, *reach, band, points, out, spare),
                }
            }
            Kind::Cut(a, b, reach) => {
                let band = spare.band.turned().wider(0.0, *reach);
                two(
                    [(a, band.turned()), (b, band)],
                    points,
                    out,
                    spare,
                    |a, b| -join(-a, b, *reach),
                );
            }
            Kind::Meet(a, b, reach) => {
                let band = spare.band.turned().wider(0.0, *reach).turned();
                two([(a, band), (b, band)], points, out, spare, |a, b| {
                    -join(-a, -b, *reach)
                });
            }
            Kind::Grow(a, by) => {
                a.within(spare.band.wider(-by, *by), points, out, spare);
                out.iter_mut().for_each(|d| *d -= by);
            }
            Kind::Shell(a, thick) => {
                // Its two sides are as far from the middle of its skin.
                let band = Band {
                    low: -spare.band.high - thick,
                    high: spare.band.high,
                };
                a.within(band, points, out, spare);
                out.iter_mut().for_each(|d| *d = shell(*d, *thick));
            }
            Kind::Place(a, place) => {
                let mut there = spare.points.pop().unwrap_or_default();
                points.moved(&mut there, |p| place.back * (p - place.offset));
                let band = Band {
                    low: spare.band.low / place.scale,
                    high: spare.band.high / place.scale,
                };
                a.within(band, &there, out, spare);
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
                let band = spare.band.wider(amount.abs(), amount.abs());
                a.within(band, points, out, spare);
                detail(points, out, band, |p| amount * noise.at(p));
            }
            Kind::Warp(a, noise, amount) => {
                let mut there = spare.points.pop().unwrap_or_default();
                points.moved(&mut there, |p| noise.shift(p, *amount));
                a.fill(&there, out, spare);
                spare.points.push(there);
            }
            Kind::Carved(a, pattern, deep) => {
                let band = spare.band.wider(*deep, 0.0);
                a.within(band, points, out, spare);
                detail(points, out, band, |p| deep * a.gap(pattern, p));
            }
            Kind::Layer(a, _) => a.fill(points, out, spare),
        }
    }

    /// Like [`fill`](Self::fill), for a shape whose distances matter in `band`.
    fn within(&self, band: Band, points: &Points, out: &mut [f32], spare: &mut Spare) {
        let whole = std::mem::replace(&mut spare.band, band);
        self.fill(points, out, spare);
        spare.band = whole;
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
            Kind::Join(shapes, reach) => match &shapes[..] {
                [a, b] => join(a.at(p), b.at(p), *reach),
                _ => {
                    let mut away: Vec<f32> = shapes.iter().map(|s| s.at(p)).collect();
                    melt(&mut away, *reach).0
                }
            },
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
                let (mut found, low, high) = nearest(shapes, p, reach, paint, 0.0);
                if found.len() == 1 {
                    return (found.swap_remove(0).0, low, high);
                }
                let kept = found.into_iter().map(|near| near.0).collect();
                (same(Kind::Any(kept)), low, high)
            }
            Kind::Join(shapes, melts) => {
                let (mut found, ..) = nearest(shapes, p, reach, paint, *melts);
                if found.len() == 1 {
                    return found.swap_remove(0);
                }
                // Melted distances grow with each of theirs.
                let mut lows: Vec<f32> = found.iter().map(|near| near.1).collect();
                let mut highs: Vec<f32> = found.iter().map(|near| near.2).collect();
                let (low, _) = melt(&mut lows, *melts);
                let (high, _) = melt(&mut highs, *melts);
                let kept = found.into_iter().map(|near| near.0).collect();
                (same(Kind::Join(kept, *melts)), low, high)
            }
            Kind::Cut(a, b, melt) => {
                let (a, b) = (a.near_by(p, reach, paint), b.near_by(p, reach, paint));
                if a.1 + b.1 > *melt {
                    return a;
                }
                let (low, high) = (-join(-a.1, b.2, *melt), -join(-a.2, b.1, *melt));
                (same(Kind::Cut(a.0, b.0, *melt)), low, high)
            }
            Kind::Meet(a, b, melt) => {
                let (a, b) = (a.near_by(p, reach, paint), b.near_by(p, reach, paint));
                let (low, high) = (-join(-a.1, -b.1, *melt), -join(-a.2, -b.2, *melt));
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

/// `shapes` as [`Shape::near_by`] gives each, less those too far to be nearest or, melted by `melt`, to
/// change what's nearest, and the least and most of the nearest's distances.
fn nearest(
    shapes: &[Shape],
    p: Vec3,
    reach: f32,
    paint: bool,
    melt: f32,
) -> (Vec<(Shape, f32, f32)>, f32, f32) {
    let mut found = Vec::with_capacity(shapes.len().min(16));
    let (mut low, mut high) = (f32::INFINITY, f32::INFINITY);
    for shape in shapes {
        // Its box is a quick bound for one far off.
        let (from, to) = shape.bounds();
        let away = shape::long((from - p).max(p - to).max(Vec3::ZERO)) - reach;
        if away * shape.0.slope > high + melt {
            continue;
        }
        let near = shape.near_by(p, reach, paint);
        low = low.min(near.1);
        high = high.min(near.2);
        found.push(near);
    }
    found.retain(|near| near.1 <= high + melt);
    (found, low, high)
}

fn two(
    [(a, of_a), (b, of_b)]: [(&Shape, Band); 2],
    points: &Points,
    out: &mut [f32],
    spare: &mut Spare,
    f: impl Fn(f32, f32) -> f32,
) {
    a.within(of_a, points, out, spare);
    let mut other = spare.numbers(points.len());
    b.within(of_b, points, &mut other, spare);
    for (d, other) in out.iter_mut().zip(&other) {
        *d = f(*d, *other);
    }
    spare.numbers.push(other);
}

/// The distances of three `shapes` or more melted by `reach`, whose own matter in `band`.
fn several(
    shapes: &[Shape],
    reach: f32,
    band: Band,
    points: &Points,
    out: &mut [f32],
    spare: &mut Spare,
) {
    let count = points.len();
    let mut each = spare.numbers(count * shapes.len());
    if count > 0 {
        for (shape, out) in shapes.iter().zip(each.chunks_exact_mut(count)) {
            shape.within(band, points, out, spare);
        }
    }
    let mut near = spare.numbers(shapes.len());
    for (at, out) in out.iter_mut().enumerate() {
        for (near, away) in near.iter_mut().zip(each[at..].iter().step_by(count)) {
            *near = *away;
        }
        *out = melt(&mut near, reach).0;
    }
    spare.numbers.push(near);
    spare.numbers.push(each);
}

/// The least of the distances `away`, melted together where they're within `reach` of each other, and
/// the distance that those which tell in it are under. It leaves `away` in another order.
///
/// It's the least that a mix of them comes to, where a mix by the shares `w` is let off
/// `reach / 2 * (1 - sum(w * w))`. The share of each is how far under it is, over `reach`. So it's
/// smooth, doesn't turn on their order, and is [`join`]'s for two.
pub(crate) fn melt(away: &mut [f32], reach: f32) -> (f32, f32) {
    let least = away.iter().copied().fold(f32::INFINITY, least);
    // How far from the least those that tell are, and that goes down as those past it are left out.
    let mut far = reach;
    let mut kept = away.len();
    loop {
        let (mut sum, mut squares, mut count) = (0.0, 0.0, 0);
        for at in 0..kept {
            let past = away[at] - least;
            if past < far {
                away.swap(count, at);
                sum += past;
                squares += past * past;
                count += 1;
            }
        }
        if count < 2 {
            return (least, least + reach);
        }
        let share = (reach + sum) / count as f32;
        if count == kept && share >= far || share == far {
            let off = (reach * reach - count as f32 * share * share + squares) / (2.0 * reach);
            return (least - off, least + share);
        }
        (far, kept) = (share, count);
    }
}

/// Adds `f` to the distances in `band`, as nothing sees fine detail elsewhere.
fn detail(points: &Points, out: &mut [f32], band: Band, f: impl Fn(Vec3) -> f32) {
    for (((x, y), z), out) in points.x.iter().zip(&points.y).zip(&points.z).zip(out) {
        if band.holds(*out) {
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
