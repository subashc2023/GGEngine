//! Fields: an outline's runs, their colors, and the texels nearest to them.

use std::mem;

use gg_core::math::DVec2;

use crate::outline::Piece;

/// The sine of the least angle that's a corner, about 1.7 degrees.
const CORNER: f64 = 0.03;

/// How much less a squared distance must be to count as nearer, in squared texels.
const TIE: f64 = 1e-9;

/// How far past the range runs are measured, in texels, so that texels beside one within it, which
/// the sampler mixes with it, are measured too.
const PAST: f64 = 1.0;

/// How near two runs are across a texel for it to count that their colors differ, in texels.
const CLOSE: f64 = 4.0;

/// What a corner counts for in choosing colors: more than any two runs' nearness.
const CORNERED: f64 = 1e6;

/// How many times each run's color is chosen. Most outlines settle in two.
const CHOICES: usize = 4;

/// A smooth run of an outline, from corner to corner: what one distance is measured to.
pub(crate) struct Run {
    pub(crate) pieces: Vec<Piece>,
    /// The run it meets at its end. `None` for one without corners, which goes all around.
    next: Option<usize>,
}

/// The runs of `loops`.
pub(crate) fn runs(loops: Vec<Vec<Piece>>) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for mut pieces in loops {
        let count = pieces.len();
        let corner = |at: usize| {
            let (before, after) = (pieces[(at + count - 1) % count].arrives, pieces[at].leaves);
            before.dot(after) <= 0.0 || before.perp_dot(after).abs() > CORNER
        };
        let mut corners: Vec<usize> = (0..count).filter(|&at| corner(at)).collect();
        let Some(&start) = corners.first() else {
            runs.push(Run { pieces, next: None });
            continue;
        };
        pieces.rotate_left(start);
        corners.iter_mut().for_each(|corner| *corner -= start);
        if corners.len() == 1 && count > 1 {
            // A drop's one corner is where its two halves meet.
            corners.push(middle(&pieces));
        }
        let first = runs.len();
        for (at, &corner) in corners.iter().enumerate().rev() {
            let pieces = pieces.split_off(corner);
            let next = Some(first + (at + 1) % corners.len());
            runs.push(Run { pieces, next });
        }
        runs[first..].reverse();
    }
    runs
}

/// Which of `pieces`, after the first, starts nearest past the middle of their length, or the last.
fn middle(pieces: &[Piece]) -> usize {
    let length = |piece: &Piece| (piece.to - piece.from).length();
    let half = pieces.iter().map(length).sum::<f64>() / 2.0;
    let mut before = 0.0;
    let past = pieces.iter().position(|piece| {
        before += length(piece);
        before >= half
    });
    past.map_or(1, |at| at + 1).min(pieces.len() - 1)
}

/// How near a run is to a point.
#[derive(Clone, Copy)]
pub(crate) struct Near {
    /// The squared distance, in squared texels.
    pub(crate) squared: f64,
    /// The distance to the run's edge, above 0 to its left, which is inside. Past the run's end,
    /// it's to the line that the run ends along.
    edge: f64,
}

impl Near {
    pub(crate) const FAR: Self = Self {
        squared: f64::INFINITY,
        edge: 0.0,
    };

    /// Whether it's nearer than `other`.
    ///
    /// Two runs are as near to a point past their corner. The point is on the side that the one
    /// it's more squarely beside says.
    fn nearer(&self, other: &Self) -> bool {
        let farther = self.squared - other.squared;
        farther < -TIE || (farther < TIE && self.edge.abs() > other.edge.abs())
    }
}

/// A piece with what its distances are found from.
pub(crate) struct Measure {
    from: DVec2,
    to: DVec2,
    /// A unit vector.
    way: DVec2,
    length: f64,
    /// The ways its run goes at its ends, where they're also the run's.
    leaves: Option<DVec2>,
    arrives: Option<DVec2>,
}

impl Run {
    pub(crate) fn measures(&self) -> impl Iterator<Item = Measure> {
        let last = self.pieces.len() - 1;
        self.pieces.iter().enumerate().map(move |(at, piece)| {
            let length = (piece.to - piece.from).length();
            Measure {
                from: piece.from,
                to: piece.to,
                way: (piece.to - piece.from) / length,
                length,
                leaves: (self.next.is_some() && at == 0).then_some(piece.leaves),
                arrives: (self.next.is_some() && at == last).then_some(piece.arrives),
            }
        })
    }
}

impl Measure {
    /// How near the piece is to `point`.
    pub(crate) fn near(&self, point: DVec2) -> Near {
        let off = point - self.from;
        let along = off.dot(self.way);
        let across = self.way.perp_dot(off);
        if along > 0.0 && along < self.length {
            return Near {
                squared: across * across,
                edge: across,
            };
        }
        let (off, end) = match along > 0.0 {
            true => (point - self.to, self.arrives),
            false => (off, self.leaves),
        };
        let squared = off.length_squared();
        let edge = match end {
            Some(way) if way.dot(off) * along > 0.0 => way.perp_dot(off),
            _ => squared.sqrt().copysign(across),
        };
        Near { squared, edge }
    }

    /// The lower left and upper right corners of the box within `reach` of it.
    pub(crate) fn bounds(&self, reach: f64) -> [DVec2; 2] {
        [
            self.from.min(self.to) - reach,
            self.from.max(self.to) + reach,
        ]
    }

    /// From where to where across points `up` from the cell's bottom may be within `reach` of it.
    fn span(&self, up: f64, reach: f64) -> [f64; 2] {
        let rise = self.to.y - self.from.y;
        let ends = match rise == 0.0 {
            true => [self.from.x, self.to.x],
            // Where it's as high as the lowest and the highest points so near.
            false => [up - reach, up + reach].map(|y| {
                let share = ((y - self.from.y) / rise).clamp(0.0, 1.0);
                self.from.x + (self.to.x - self.from.x) * share
            }),
        };
        [ends[0].min(ends[1]) - reach, ends[0].max(ends[1]) + reach]
    }
}

/// The texels or patches from `from` to `to` that a cell of `most` has.
pub(crate) fn within(from: f64, to: f64, most: usize) -> std::ops::Range<usize> {
    from.max(0.0) as usize..(to.ceil().max(0.0) as usize).min(most)
}

/// The runs nearest to a texel's middle, the nearest first. Where there are fewer, [`Near::FAR`].
///
/// Three are enough. The nearest run's two channels decide what the texel draws. The third matters
/// only between it and a texel that another run is nearest to.
type Nearest = [(Near, u32); 3];

/// Each texel's nearest of `runs`, of those within `reach`.
fn nearest(runs: &[Run], [width, height]: [usize; 2], reach: f64) -> Vec<Nearest> {
    let mut nearest = vec![[(Near::FAR, 0); 3]; width * height];
    let mut nears = vec![Near::FAR; width * height];
    for (run, index) in runs.iter().zip(0..) {
        let mut touched = height..0;
        for piece in run.measures() {
            let [low, high] = piece.bounds(reach);
            let rows = within(low.y, high.y, height);
            touched = touched.start.min(rows.start)..touched.end.max(rows.end);
            for y in rows {
                let up = y as f64 + 0.5;
                let [from, to] = piece.span(up, reach);
                for x in within(from, to, width) {
                    let near = piece.near(DVec2::new(x as f64 + 0.5, up));
                    let held = &mut nears[y * width + x];
                    if near.nearer(held) {
                        *held = near;
                    }
                }
            }
        }
        for at in touched.start * width..touched.end * width {
            let near = mem::replace(&mut nears[at], Near::FAR);
            // One farther is left out, because a run that wasn't measured here may be nearer.
            if near.squared <= reach * reach
                && let Some(place) = nearest[at].iter().position(|(held, _)| near.nearer(held))
            {
                nearest[at][place..].rotate_right(1);
                nearest[at][place] = (near, index);
            }
        }
    }
    nearest
}

/// The channel each of `runs` leaves out, of red, green and blue.
///
/// Runs that meet at a corner leave out different ones. So do runs near each other, where three
/// colors allow it: a stroke or a gap thinner than a texel then has each of its edges in a channel
/// that goes straight through it.
fn colors(runs: &[Run], nearest: &[Nearest]) -> Vec<usize> {
    const NONE: usize = 3;
    // Each run's neighbors, and how much it counts that their colors differ.
    let mut close: Vec<Vec<(usize, f64)>> = vec![Vec::new(); runs.len()];
    let mut add = |a: usize, b: usize, weight: f64| {
        for (run, other) in [(a, b), (b, a)] {
            match close[run].iter_mut().find(|(held, _)| *held == other) {
                Some((_, sum)) => *sum += weight,
                None => close[run].push((other, weight)),
            }
        }
    };
    for (at, run) in runs.iter().enumerate() {
        if let Some(next) = run.next {
            add(at, next, CORNERED);
        }
    }
    for held in nearest {
        for (a, b) in [(0, 1), (0, 2), (1, 2)] {
            let apart = held[a].0.squared.sqrt() + held[b].0.squared.sqrt();
            if apart < CLOSE {
                let share = 1.0 - apart / CLOSE;
                add(held[a].1 as usize, held[b].1 as usize, share * share);
            }
        }
    }
    let mut colors = vec![NONE; runs.len()];
    for _ in 0..CHOICES {
        for (run, close) in close.iter().enumerate() {
            let mut alike = [0.0; NONE + 1];
            for &(other, weight) in close {
                alike[colors[other]] += weight;
            }
            let least = (0..NONE).min_by(|&a, &b| alike[a].total_cmp(&alike[b]));
            colors[run] = least.expect("there are three");
        }
    }
    colors
}

/// A cell's texels, before [`correct`](crate::correct). `inside` says which have their middles
/// inside the outline.
pub(crate) fn texels(runs: &[Run], size: [usize; 2], range: f64, inside: &[bool]) -> Vec<[u8; 4]> {
    let nearest = nearest(runs, size, range / 2.0 + PAST);
    let colors = colors(runs, &nearest);
    let byte = |distance: f64| {
        let share = (distance / range + 0.5).clamp(0.0, 1.0);
        (share * 255.0).round() as u8
    };
    let texels = nearest.iter().zip(inside).map(|(held, &inside)| {
        let side = if inside { 1.0 } else { -1.0 };
        let [r, g, b] = [0, 1, 2].map(|channel| {
            let mut held = held.iter().filter(|(near, _)| near.squared.is_finite());
            let near = held.find(|(_, run)| colors[*run as usize] != channel);
            near.map_or(side * range, |(near, _)| near.edge)
        });
        // An edge that turns back on itself, as in a hook far smaller than a texel, can have the
        // texel on its wrong side.
        let turned = if median(r, g, b) * side < 0.0 {
            -1.0
        } else {
            1.0
        };
        let [r, g, b] = [r, g, b].map(|edge| byte(edge * turned));
        [r, g, b, byte(held[0].0.squared.sqrt().min(range) * side)]
    });
    texels.collect()
}

/// The middle one of three distances.
pub(crate) fn median(r: f64, g: f64, b: f64) -> f64 {
    r.min(g).max(r.max(g).min(b))
}
