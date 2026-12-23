//! Spacing: how far apart letters are set, by how near their edges come.
//!
//! Two letters look as far apart as two others when their edges push each other away as hard. Each
//! row's edges push by the inverse square of the gap between them, so what's near counts and what's
//! far hardly does. Two straight stems [`Room::spacing`] apart set how hard.
//!
//! A letter's bearings space it against a stem on each side. What a pair needs past that is its
//! kerning.

use std::collections::BTreeMap;

use gg_core::math::DVec2;

use crate::pen::Outline;

/// Rows a letter's edges are taken at, from [`LOW`] up, a hundredth and a half of an em apart.
const ROWS: usize = 90;
const LOW: f64 = -34.0;
const ROW: f64 = 1.5;

/// How much farther than it is a gap counts as, so that edges that touch don't push forever.
const SOFT: f64 = 5.0;

/// The deepest a letter's edge goes in from its outermost point: what's behind shows no farther.
const DEEP: f64 = 17.0;

/// The nearest two letters come at any row, as a share of the room between stems: a T's arm and an
/// h beside it push at few rows, and would touch.
const NEAREST: f64 = 0.5;

/// The least kerning that's kept.
const LEAST: f64 = 0.7;

/// How a font's letters are spaced.
pub(crate) struct Room {
    /// Between two straight stems.
    pub(crate) spacing: f64,
    /// How tall a stem to space by is.
    pub(crate) cap: f64,
}

/// A letter's left and right edges at each row it has something in.
#[derive(Clone, Debug)]
pub(crate) struct Edges {
    rows: Vec<Option<[f64; 2]>>,
    /// Its leftmost and rightmost points.
    sides: [f64; 2],
}

impl Edges {
    /// Those of `outlines`, upright again if they lean by `slant`. `None` if they're empty.
    pub(crate) fn of(outlines: &[Outline], slant: f64) -> Option<Self> {
        let mut rows: Vec<Option<[f64; 2]>> = vec![None; ROWS];
        let mut sides = [f64::INFINITY, f64::NEG_INFINITY];
        for outline in outlines {
            // Controls stand in for their curves, which come within a hair of them.
            for (at, (from, _)) in outline.iter().enumerate() {
                let (to, _) = outline[(at + 1) % outline.len()];
                let upright = |at: DVec2| DVec2::new(at.x - at.y * slant, at.y);
                let (from, to) = (upright(*from), upright(to));
                let steps = ((to - from).length() / (ROW / 3.0)).ceil().max(1.0) as usize;
                for step in 0..=steps {
                    let at = from.lerp(to, step as f64 / steps as f64);
                    sides = [sides[0].min(at.x), sides[1].max(at.x)];
                    let row = ((at.y - LOW) / ROW).floor();
                    if (0.0..ROWS as f64).contains(&row) {
                        let row = &mut rows[row as usize];
                        *row = Some(
                            row.map_or([at.x; 2], |[low, high]| [low.min(at.x), high.max(at.x)]),
                        );
                    }
                }
            }
        }
        (sides[0] <= sides[1]).then_some(Self { rows, sides })
    }

    /// A stem from the baseline up to `top`, no wider than a line.
    fn stem(top: f64) -> Self {
        let row = |row: usize| (0.0..top).contains(&(LOW + (row as f64 + 0.5) * ROW));
        Self {
            rows: (0..ROWS).map(|at| row(at).then_some([0.0; 2])).collect(),
            sides: [0.0; 2],
        }
    }

    /// The first and last rows it has something in.
    fn span(&self) -> [usize; 2] {
        let has = |row: &Option<[f64; 2]>| row.is_some();
        let first = self.rows.iter().position(has).unwrap_or(0);
        [first, self.rows.iter().rposition(has).unwrap_or(0)]
    }
}

/// How far `after`'s start is from `before`'s, so they look as far apart as stems do.
fn apart(before: &Edges, after: &Edges, room: &Room) -> f64 {
    let ([a, b], [c, d]) = (before.span(), after.span());
    let (first, last) = (a.max(c), b.min(d));
    // Letters that share few rows, as a dash and an L do, are held off by all of either's.
    let (first, last) = if last < first + 3 {
        (a.min(c), b.max(d))
    } else {
        (first, last)
    };
    let right = |row: usize| {
        let edge = before.rows[row].map_or(f64::NEG_INFINITY, |[_, right]| right);
        edge.max(before.sides[1] - DEEP)
    };
    let left = |row: usize| {
        let edge = after.rows[row].map_or(f64::INFINITY, |[left, _]| left);
        edge.min(after.sides[0] + DEEP)
    };
    let gaps: Vec<f64> = (first..=last).map(|row| left(row) - right(row)).collect();
    let push = |apart: f64| -> f64 {
        let pushes = gaps.iter().map(|gap| {
            let far = (gap + apart + SOFT).max(1.0);
            1.0 / (far * far)
        });
        pushes.sum::<f64>() / gaps.len() as f64
    };
    let far = room.spacing + SOFT;
    let wanted = 1.0 / (far * far);
    let nearest = gaps.iter().copied().fold(f64::INFINITY, f64::min);
    // The push falls as they part, so the place is between as near as any two may come and far off.
    let closest = room.spacing * NEAREST - nearest;
    let (mut near, mut far) = (closest, closest + 100.0);
    for _ in 0..24 {
        let middle = (near + far) / 2.0;
        if push(middle) > wanted {
            near = middle;
        } else {
            far = middle;
        }
    }
    (near + far) / 2.0
}

/// How letters are set side by side, in hundredths of an em.
pub(crate) struct Spaced {
    /// Where each letter's drawing starts from its place, and how far on the next one's place is.
    pub(crate) bearings: BTreeMap<char, [f64; 2]>,
    pub(crate) kerning: BTreeMap<(char, char), f64>,
}

/// Spaces `letters` out in `room`.
pub(crate) fn spaced(letters: &BTreeMap<char, &Edges>, room: &Room) -> Spaced {
    let stem = Edges::stem(room.cap);
    let half = room.spacing / 2.0;
    // Before each letter, and after it, from its own zero.
    let sides: BTreeMap<char, [f64; 2]> = letters
        .iter()
        .map(|(&letter, edges)| {
            let before = apart(&stem, edges, room) - half;
            (letter, [before, apart(edges, &stem, room) - half])
        })
        .collect();
    // Digits take one room each, so a count doesn't jiggle as it changes.
    let digits = || ('0'..='9').filter_map(|digit| sides.get(&digit));
    let widest = digits()
        .map(|[before, after]| before + after)
        .fold(0.0, f64::max);
    let bearings: BTreeMap<char, [f64; 2]> = sides
        .iter()
        .map(|(&letter, &[before, after])| {
            let advance = before + after;
            let extra = if letter.is_ascii_digit() {
                widest - advance
            } else {
                0.0
            };
            (letter, [before + extra / 2.0, advance + extra])
        })
        .collect();
    let mut kerning = BTreeMap::new();
    // Letters and the marks beside them. An accented letter is kerned to plain ones only, as each
    // pair takes room in the font.
    let marks = ".,:;!?'\"-–()‘’“”…";
    let kerned = |letter: &char| letter.is_alphabetic() || marks.contains(*letter);
    for (&first, before) in letters.iter().filter(|(letter, _)| kerned(letter)) {
        for (&second, after) in letters.iter().filter(|(letter, _)| kerned(letter)) {
            if !first.is_ascii() && !second.is_ascii() {
                continue;
            }
            let by = apart(before, after, room) - sides[&first][1] - sides[&second][0];
            let by = by.clamp(-12.0, 5.0);
            if by.abs() >= LEAST {
                kerning.insert((first, second), by);
            }
        }
    }
    Spaced { bearings, kerning }
}
