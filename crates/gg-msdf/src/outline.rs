//! Outlines: contours flattened, and the edge of what they fill.

use std::mem;
use std::ops::Range;

use gg_core::math::DVec2;

use crate::{Curve, MOST_PIECES, Work};

/// How far a flattened curve may be from the curve, in texels: an eighth of a field's step.
const FLAT: f64 = 1.0 / 256.0;

/// Points a texel is divided into, each way. Pieces start and end at them.
///
/// Products of two differences of such points are exact in an `f64`, across 8,192 texels. So
/// [`side`] is exact, and pieces that meet or lie along each other are found to.
const GRID: f64 = 4096.0;

/// The point of the [`GRID`] nearest to `point`.
fn on_grid(point: DVec2) -> DVec2 {
    (point * GRID).round() / GRID
}

impl Curve {
    /// The second derivative at its start and its end, between which it's linear.
    fn bend(&self) -> [DVec2; 2] {
        match *self {
            Self::Line(_) => [DVec2::ZERO; 2],
            Self::Quad([a, b, c]) => [2.0 * (a - 2.0 * b + c); 2],
            Self::Cubic([a, b, c, d]) => [6.0 * (a - 2.0 * b + c), 6.0 * (b - 2.0 * c + d)],
        }
    }

    /// The point at `t`.
    fn at(&self, t: f64) -> DVec2 {
        let s = 1.0 - t;
        match *self {
            Self::Line([a, b]) => a * s + b * t,
            Self::Quad([a, b, c]) => a * (s * s) + b * (2.0 * s * t) + c * (t * t),
            Self::Cubic([a, b, c, d]) => {
                a * (s * s * s) + b * (3.0 * s * s * t) + c * (3.0 * s * t * t) + d * (t * t * t)
            }
        }
    }

    /// The way it goes at `t`, a unit vector, or zero where it stops, as at a control point on an
    /// end.
    fn way(&self, t: f64) -> DVec2 {
        let s = 1.0 - t;
        let way = match *self {
            Self::Line([a, b]) => b - a,
            Self::Quad([a, b, c]) => (b - a) * s + (c - b) * t,
            Self::Cubic([a, b, c, d]) => {
                (b - a) * (s * s) + (c - b) * (2.0 * s * t) + (d - c) * (t * t)
            }
        };
        if way.length_squared() > 1e-12 {
            way.normalize()
        } else {
            DVec2::ZERO
        }
    }
}

/// A straight piece of a contour.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Piece {
    pub(crate) from: DVec2,
    pub(crate) to: DVec2,
    /// The ways its curve goes at its ends, unit vectors.
    pub(crate) leaves: DVec2,
    pub(crate) arrives: DVec2,
}

impl Piece {
    fn reversed(self) -> Self {
        Self {
            from: self.to,
            to: self.from,
            leaves: -self.arrives,
            arrives: -self.leaves,
        }
    }

    /// Its two parts, cut at `point`, a `share` along it.
    fn cut(self, share: f64, point: DVec2) -> [Self; 2] {
        let way = self.leaves.lerp(self.arrives, share);
        let way = way.normalize_or(self.leaves);
        let first = Self {
            to: point,
            arrives: way,
            ..self
        };
        let second = Self {
            from: point,
            leaves: way,
            ..self
        };
        [first, second]
    }

    fn low(&self) -> DVec2 {
        self.from.min(self.to)
    }

    fn high(&self) -> DVec2 {
        self.from.max(self.to)
    }

    /// How far along it `point` is, from 0 at its start to 1 at its end.
    fn along(&self, point: DVec2) -> f64 {
        let way = self.to - self.from;
        (point - self.from).dot(way) / way.length_squared()
    }
}

/// Twice the area of `a`, `b` and `c`: above 0 where `c` is left of the way from `a` to `b`. Exact
/// for points on the [`GRID`].
fn side(a: DVec2, b: DVec2, c: DVec2) -> f64 {
    (b - a).perp_dot(c - a)
}

/// `contours` as pieces, without those of no length. `None` for over [`MOST_PIECES`].
pub(crate) fn flatten(contours: &[Vec<Curve>]) -> Option<Vec<Vec<Piece>>> {
    let mut left = MOST_PIECES;
    let flat = contours.iter().map(|contour| {
        let mut pieces = Vec::new();
        for curve in contour {
            // At its middle, a chord over a step of `t` is off by an eighth of the second
            // derivative, times the step squared.
            let bend = curve.bend();
            let most = bend[0].length().max(bend[1].length());
            let steps = (most / (8.0 * FLAT)).sqrt().ceil().max(1.0);
            left = left.checked_sub(steps as usize)?;
            let (mut from, mut leaves) = (on_grid(curve.at(0.0)), curve.way(0.0));
            for step in 1..=steps as u32 {
                let t = f64::from(step) / steps;
                let mut at = curve.at(t);
                if f64::from(step) < steps {
                    // Out by two thirds of that, so the chords are off by nothing on the whole.
                    // Within the curve, they would thin every bowl.
                    at -= bend[0].lerp(bend[1], t) / (12.0 * steps * steps);
                }
                let (to, arrives) = (on_grid(at), curve.way(t));
                if to != from {
                    let or_chord = |way: DVec2| match way == DVec2::ZERO {
                        true => (to - from).normalize(),
                        false => way,
                    };
                    pieces.push(Piece {
                        from,
                        to,
                        leaves: or_chord(leaves),
                        arrives: or_chord(arrives),
                    });
                }
                (from, leaves) = (to, arrives);
            }
        }
        Some(pieces)
    });
    flat.collect()
}

/// Whether `contours` fill, by the nonzero rule, each point of a cell's `size`.
///
/// The points are `per` a texel each way, evenly apart, so one alone is at a texel's middle.
/// Returns `None` if the grid's dimensions overflow `usize`.
pub(crate) fn fill(contours: &[Vec<Piece>], size: [usize; 2], per: usize) -> Option<Vec<bool>> {
    let width = size[0].checked_mul(per)?;
    let height = size[1].checked_mul(per)?;
    if width == 0 || height == 0 {
        return Some(Vec::new());
    }
    let count = width.checked_mul(height)?;
    // How the winding number changes at each point, from the one before it in its row.
    let mut winds = vec![0_i32; count];
    for &Piece { from, to, .. } in contours.iter().flatten() {
        let [from, to] = [from, to].map(|end| end * per as f64 - 0.5);
        let (low, high) = (from.y.min(to.y).ceil(), from.y.max(to.y).ceil());
        let slope = (to.x - from.x) / (to.y - from.y);
        for row in low.max(0.0) as usize..(high.max(0.0) as usize).min(height) {
            let across = from.x + (row as f64 - from.y) * slope;
            let across = across.ceil().max(0.0) as usize;
            if across < width {
                winds[row * width + across] += if to.y > from.y { -1 } else { 1 };
            }
        }
    }
    let rows = winds.chunks(width).flat_map(|row| {
        row.iter().scan(0, |winding, change| {
            *winding += change;
            Some(*winding != 0)
        })
    });
    Some(rows.collect())
}

/// The edge of what `contours` fill by the nonzero rule, as closed loops with the inside to their
/// left. `None` if that's more than `work` has left.
pub(crate) fn union(contours: Vec<Vec<Piece>>, work: &mut Work) -> Option<Vec<Vec<Piece>>> {
    let chains = chains(cut(contours, work)?);
    let pieces: Vec<Piece> = chains.iter().flatten().copied().collect();
    // Each chain looks at every piece, and then for the one after it.
    let total = pieces.len().checked_add(chains.len())?;
    let steps = chains.len().checked_mul(total)?;
    work.take(steps)?;
    let mut first = 0;
    let mut edges: Vec<Vec<Piece>> = Vec::new();
    for mut chain in chains {
        let count = chain.len();
        match inside(&pieces, first..first + count) {
            Some(Side::Left) => edges.push(chain),
            Some(Side::Right) => {
                chain.reverse();
                edges.push(chain.into_iter().map(Piece::reversed).collect());
            }
            None => {}
        }
        first += count;
    }
    // An edge goes on as one that starts where it ends.
    let mut loops = Vec::new();
    while !edges.is_empty() {
        let mut joined = edges.remove(0);
        let start = joined[0].from;
        while let Some(end) = joined.last().map(|piece| piece.to)
            && end != start
            && let Some(next) = edges.iter().position(|edge| edge[0].from == end)
        {
            joined.extend(edges.remove(next));
        }
        loops.push(joined);
    }
    Some(loops)
}

/// `contours` with their pieces cut wherever another crosses or touches them. `None` like
/// [`union`], and for over [`MOST_PIECES`] cuts.
fn cut(mut contours: Vec<Vec<Piece>>, work: &mut Work) -> Option<Vec<Vec<Piece>>> {
    // By their left ends, so each is compared only with those beside it.
    let mut sorted: Vec<(Piece, [usize; 2])> = Vec::new();
    for (contour, pieces) in contours.iter().enumerate() {
        let pieces = pieces.iter().enumerate();
        sorted.extend(pieces.map(|(at, &piece)| (piece, [contour, at])));
    }
    sorted.sort_by(|(a, _), (b, _)| a.low().x.total_cmp(&b.low().x));
    let mut cuts: Vec<([usize; 2], f64, DVec2)> = Vec::new();
    for (i, (a, of_a)) in sorted.iter().enumerate() {
        let (low, high) = (a.low(), a.high());
        if cuts.len() > MOST_PIECES {
            return None;
        }
        let mut add = |piece: &Piece, of: [usize; 2], point: DVec2| {
            if point != piece.from && point != piece.to {
                cuts.push((of, piece.along(point), point));
            }
        };
        for (b, of_b) in &sorted[i + 1..] {
            if b.low().x > high.x {
                break;
            }
            work.take(1)?;
            if b.low().y > high.y || b.high().y < low.y {
                continue;
            }
            let by_a = [b.from, b.to].map(|end| side(a.from, a.to, end));
            let by_b = [a.from, a.to].map(|end| side(b.from, b.to, end));
            if by_a[0] * by_a[1] < 0.0 && by_b[0] * by_b[1] < 0.0 {
                let share = by_a[0] / (by_a[0] - by_a[1]);
                let point = on_grid(b.from.lerp(b.to, share));
                add(a, *of_a, point);
                add(b, *of_b, point);
                continue;
            }
            // An end of one on the other, as where one starts beside another's middle, or lies
            // along it.
            for (piece, of, sides, ends) in [(a, of_a, by_a, b), (b, of_b, by_b, a)] {
                for (side, end) in sides.into_iter().zip([ends.from, ends.to]) {
                    if side == 0.0 && (0.0..1.0).contains(&piece.along(end)) {
                        add(piece, *of, end);
                    }
                }
            }
        }
    }
    if cuts.is_empty() {
        return Some(contours);
    }
    cuts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut cuts = cuts.into_iter().peekable();
    for (contour, pieces) in contours.iter_mut().enumerate() {
        for (at, mut piece) in mem::take(pieces).into_iter().enumerate() {
            while let Some((_, _, point)) = cuts.next_if(|(of, ..)| *of == [contour, at]) {
                if point != piece.from {
                    let [first, rest] = piece.cut(piece.along(point), point);
                    pieces.push(first);
                    piece = rest;
                }
            }
            pieces.push(piece);
        }
    }
    Some(contours)
}

/// `contours` cut apart at the points where several pieces start.
///
/// What's on each side of a chain is the same along all of it, because nothing meets it between
/// its ends.
fn chains(contours: Vec<Vec<Piece>>) -> Vec<Vec<Piece>> {
    let key = |point: DVec2| [point.x.to_bits(), point.y.to_bits()];
    let starts = contours.iter().flatten().map(|piece| key(piece.from));
    let mut starts: Vec<[u64; 2]> = starts.collect();
    starts.sort_unstable();
    let shared = starts.windows(2).filter(|pair| pair[0] == pair[1]);
    let shared: Vec<[u64; 2]> = shared.map(|pair| pair[0]).collect();
    let shared = |piece: &Piece| shared.binary_search(&key(piece.from)).is_ok();
    let mut chains: Vec<Vec<Piece>> = Vec::new();
    for mut pieces in contours.into_iter().filter(|pieces| !pieces.is_empty()) {
        let first = pieces.iter().position(shared);
        pieces.rotate_left(first.unwrap_or(0));
        for (at, piece) in pieces.into_iter().enumerate() {
            match chains.last_mut() {
                Some(chain) if at > 0 && !shared(&piece) => chain.push(piece),
                _ => chains.push(vec![piece]),
            }
        }
    }
    chains
}

/// A side of a piece, seen along it.
enum Side {
    Left,
    Right,
}

/// Which side of `chain`, a chain of `pieces`, is inside what they fill, if it's their edge.
///
/// `None` for a chain inside or outside, and for all but the first of chains that lie along each
/// other.
fn inside(pieces: &[Piece], chain: Range<usize>) -> Option<Side> {
    // Seen from the middle of its longest piece, farthest from what it meets.
    let length = |&at: &usize| (pieces[at].to - pieces[at].from).length_squared();
    let seen = chain.max_by(|a, b| length(a).total_cmp(&length(b)))?;
    let Piece { from, to, .. } = pieces[seen];
    // What a ray from there crosses gives the winding number. The ray goes along x, or along y for
    // a flat piece, with the axes swapped.
    let swapped = (to.x - from.x).abs() > (to.y - from.y).abs();
    let turned = |point: DVec2| {
        if swapped {
            DVec2::new(point.y, point.x)
        } else {
            point
        }
    };
    let middle = turned((from + to) / 2.0);
    let (mut beyond, mut along) = (0, 0);
    for (at, piece) in pieces.iter().enumerate() {
        let same = piece.from == from && piece.to == to;
        if same || (piece.from == to && piece.to == from) {
            if at < seen {
                return None;
            }
            along += if same { 1 } else { -1 };
            continue;
        }
        let [a, b] = [piece.from, piece.to].map(turned);
        let rises = a.y <= middle.y;
        if rises != (b.y <= middle.y) && (side(a, b, middle) > 0.0) == rises {
            beyond += if rises { 1 } else { -1 };
        }
    }
    // A ray from its left crosses a piece that rises, and one from its right a piece that falls.
    let [mut left, mut right] = match turned(to).y > turned(from).y {
        true => [beyond + along, beyond],
        false => [beyond, beyond - along],
    };
    if swapped {
        (left, right) = (right, left);
    }
    match (left != 0, right != 0) {
        (true, false) => Some(Side::Left),
        (false, true) => Some(Side::Right),
        _ => None,
    }
}
