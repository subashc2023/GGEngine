//! The area a `.px` layer covers, and where its copies lie ([`draw`](crate::draw)'s Layers).
//!
//! All of it is in whole numbers, so a file draws the same pixels on every platform.

use crate::draw::MOST_SIDE;
use crate::lineup::Chance;

/// The most pixels a layer's copies draw: 16 of the largest frames.
const MOST_DRAWN: u64 = 16 * (MOST_SIDE as u64).pow(2);

/// Pixels of a box, row by row, that an area holds.
pub(crate) struct Area {
    /// The box's top left, from where the layer is.
    pub from: [i64; 2],
    pub size: [u32; 2],
    pub holds: Vec<bool>,
}

impl Area {
    /// The whole of `size`, or the ellipse it holds if `round`.
    pub fn sized(size: [u32; 2], round: bool) -> Self {
        let [wide, tall] = size.map(i64::from);
        // From the middle to a pixel's, twice over, so both are whole.
        let off = |at: i64, side: i64| (2 * at + 1 - side).pow(2);
        let inside = |x: i64, y: i64| {
            let [across, down] = [off(x, wide), off(y, tall)];
            // The middle reaches every side, however thin the ellipse.
            across <= 1
                || down <= 1
                || across * tall.pow(2) + down * wide.pow(2) <= (wide * tall).pow(2)
        };
        let holds = (0..tall).flat_map(|y| (0..wide).map(move |x| [x, y]));
        Self {
            from: [0, 0],
            size,
            holds: holds.map(|[x, y]| !round || inside(x, y)).collect(),
        }
    }

    /// The shape with its corners at `points`, their sides' pixels included. With `wide`, only a line
    /// through them, which grows right where it's steep and down where it's flat.
    pub fn through(points: &[[i32; 2]], wide: Option<u32>) -> Result<Self, String> {
        let points: Vec<[i64; 2]> = points.iter().map(|at| at.map(i64::from)).collect();
        if points.len() < 2 {
            return Err(format!("`points` are 2 or more, not {}", points.len()));
        }
        let brush = i64::from(wide.unwrap_or(1));
        let most = i64::from(MOST_SIDE);
        if !(1..=most).contains(&brush) {
            return Err(format!("`wide` is 1 to {most}, not {brush}"));
        }
        let end = |axis: usize| points.iter().map(move |at| at[axis]);
        let from = [0, 1].map(|axis| end(axis).min().unwrap_or(0));
        let sides = [0, 1].map(|axis| end(axis).max().unwrap_or(0) - from[axis] + brush);
        if sides.iter().any(|&side| side > most) {
            let [wide, tall] = sides;
            return Err(format!(
                "`points` reach over {wide}×{tall} pixels, past {most} a side"
            ));
        }
        let mut area = Self {
            from,
            size: sides.map(|side| side as u32),
            holds: vec![false; (sides[0] * sides[1]) as usize],
        };
        let points: Vec<[i64; 2]> = (points.iter())
            .map(|at| [at[0] - from[0], at[1] - from[1]])
            .collect();
        for pair in points.windows(2) {
            area.line(pair[0], pair[1], brush);
        }
        if wide.is_none() {
            area.line(points[points.len() - 1], points[0], brush);
            area.inside(&points);
        } else {
            // The outer corner of a bend, which neither line reaches.
            for &[x, y] in &points[1..points.len() - 1] {
                area.hold([x, y], [brush, brush]);
            }
        }
        Ok(area)
    }

    /// Holds the box of `size` at `at`.
    fn hold(&mut self, [x, y]: [i64; 2], size: [i64; 2]) {
        for down in y..y + size[1] {
            let row = down * i64::from(self.size[0]);
            self.holds[(row + x) as usize..(row + x + size[0]) as usize].fill(true);
        }
    }

    /// Holds a line. From the upper end always, and rounded alike to both sides, so it mirrors.
    fn line(&mut self, a: [i64; 2], b: [i64; 2], brush: i64) {
        let (from, to) = match a[1] <= b[1] {
            true => (a, b),
            false => (b, a),
        };
        let [across, down] = [to[0] - from[0], to[1] - from[1]];
        let long = across.abs().max(down);
        let along = |part: i64, step: i64| {
            let near = (2 * part.abs() * step + long) / (2 * long).max(1);
            near * part.signum()
        };
        let size = match down >= across.abs() {
            true => [brush, 1],
            false => [1, brush],
        };
        for step in 0..=long {
            let at = [from[0] + along(across, step), from[1] + along(down, step)];
            self.hold(at, size);
        }
    }

    /// Holds what's between its sides, row by row, by the even-odd rule.
    fn inside(&mut self, points: &[[i64; 2]]) {
        for y in 0..i64::from(self.size[1]) {
            // Where the row crosses each side: the pixels whose middles are at it or right of it,
            // and at it or left of it.
            let mut crossed: Vec<[i64; 2]> = Vec::new();
            for (at, &a) in points.iter().enumerate() {
                let b = points[(at + 1) % points.len()];
                let (top, foot) = match a[1] <= b[1] {
                    true => (a, b),
                    false => (b, a),
                };
                if (top[1]..foot[1]).contains(&y) {
                    let tall = foot[1] - top[1];
                    let over = (foot[0] - top[0]) * (y - top[1]);
                    let left = top[0] + over.div_euclid(tall);
                    crossed.push([left + i64::from(over.rem_euclid(tall) > 0), left]);
                }
            }
            crossed.sort_unstable();
            for pair in crossed.as_chunks::<2>().0 {
                let [[from, _], [_, to]] = *pair;
                if from <= to {
                    self.hold([from, y], [to - from + 1, 1]);
                }
            }
        }
    }
}

/// How a layer is copied.
pub(crate) struct Spread {
    pub step: Option<[u32; 2]>,
    pub shift: i32,
    pub jitter: [u32; 2],
    pub seed: u64,
}

/// One copy: which of the layer's pictures, and its top left.
pub(crate) struct Copied {
    pub of: usize,
    pub at: [i64; 2],
}

impl Spread {
    /// `times` copies across and down of pictures of `sizes`, row by row.
    pub fn times(&self, sizes: &[[u32; 2]], times: [u32; 2]) -> Result<Vec<Copied>, String> {
        if !times.iter().all(|count| (1..=MOST_SIDE).contains(count)) {
            let [across, down] = times;
            return Err(format!(
                "`times` is 1 to {MOST_SIDE} each way, not {across}×{down}"
            ));
        }
        self.checked(times)?;
        let mut copies = Vec::new();
        let mut drawn = 0;
        for row in 0..i64::from(times[1]) {
            let mut x = self.first(row);
            for column in 0..i64::from(times[0]) {
                let (copy, wide) = self.copy(sizes, [column, row], x);
                self.count(&mut drawn, sizes[copy.of])?;
                copies.push(copy);
                x += wide;
            }
        }
        Ok(copies)
    }

    /// As many copies of pictures of `sizes` as cover an area of `size` from its top left.
    pub fn over(&self, sizes: &[[u32; 2]], size: [u32; 2]) -> Result<Vec<Copied>, String> {
        self.checked([2, 2])?;
        let [wide, tall] = size.map(i64::from);
        let [far, deep] = self.jitter.map(i64::from);
        let unit = self.unit(sizes);
        let mut copies = Vec::new();
        let mut drawn = 0;
        // One that strays in from past an edge covers what another left there.
        let above = -(deep.div_euclid(unit[1]) + i64::from(deep.rem_euclid(unit[1]) > 0));
        for row in above.. {
            if row * unit[1] >= tall + deep {
                break;
            }
            let mut x = self.first(row);
            while x > -far {
                x -= unit[0];
            }
            for column in 0.. {
                if x >= wide + far {
                    break;
                }
                let (copy, along) = self.copy(sizes, [column, row], x);
                let of = sizes[copy.of];
                let [left, top] = copy.at;
                if (1 - i64::from(of[0])..wide).contains(&left)
                    && (1 - i64::from(of[1])..tall).contains(&top)
                {
                    self.count(&mut drawn, of)?;
                    copies.push(copy);
                }
                x += along;
            }
        }
        Ok(copies)
    }

    /// Which of `many` pictures the layer's only copy is.
    pub fn one(&self, many: usize) -> usize {
        self.chance([0, 0]).below(many as u64) as usize
    }

    /// That its numbers are in range, a step for each way there are more than one of `times`.
    fn checked(&self, times: [u32; 2]) -> Result<(), String> {
        if let Some(step) = self.step
            && (0..2).any(|axis| step[axis] > MOST_SIDE || (step[axis] == 0 && times[axis] > 1))
        {
            let [across, down] = step;
            return Err(format!(
                "`step` is 1 to {MOST_SIDE} each way there are copies, not ({across}, {down})"
            ));
        }
        if self.shift.unsigned_abs() > MOST_SIDE {
            return Err(format!(
                "`shift` is up to {MOST_SIDE} either way, not {}",
                self.shift
            ));
        }
        if self.jitter.iter().any(|&most| most > MOST_SIDE) {
            let [across, down] = self.jitter;
            return Err(format!(
                "`jitter` is up to {MOST_SIDE} each way, not ({across}, {down})"
            ));
        }
        Ok(())
    }

    /// Where row `row` starts: every other one is shifted.
    fn first(&self, row: i64) -> i64 {
        i64::from(self.shift) * row.rem_euclid(2)
    }

    /// From a copy to the next, across and down: its `step`, or the largest picture.
    fn unit(&self, sizes: &[[u32; 2]]) -> [i64; 2] {
        let largest = |axis: usize| sizes.iter().map(|size| size[axis]).max().unwrap_or(1);
        let step = self.step.unwrap_or([largest(0), largest(1)]);
        step.map(i64::from)
    }

    /// The copy in `column` and `row`, `x` across, and how far from it the next is: without a
    /// `step`, its own width.
    fn copy(&self, sizes: &[[u32; 2]], [column, row]: [i64; 2], x: i64) -> (Copied, i64) {
        let mut chance = self.chance([column, row]);
        let of = chance.below(sizes.len() as u64) as usize;
        let mut stray = |most: u32| chance.below(2 * u64::from(most) + 1) as i64 - i64::from(most);
        let [across, down] = [stray(self.jitter[0]), stray(self.jitter[1])];
        let at = [x + across, row * self.unit(sizes)[1] + down];
        let along = self.step.map_or(sizes[of][0], |step| step[0]);
        (Copied { of, at }, i64::from(along))
    }

    /// The chances of the copy in `column` and `row`, whatever others there are.
    fn chance(&self, [column, row]: [i64; 2]) -> Chance {
        // Odd numbers unlike the generator's own step, so no copy's chances follow another's.
        let mixed = (self.seed.wrapping_mul(0xd6e8_feb8_6659_fd93))
            .wrapping_add((column as u64).wrapping_mul(0xa076_1d64_78bd_642f))
            .wrapping_add((row as u64).wrapping_mul(0xe703_7ed1_a0b4_28db));
        Chance(mixed)
    }

    /// Adds a copy of `size` to the pixels `drawn`.
    fn count(&self, drawn: &mut u64, [wide, tall]: [u32; 2]) -> Result<(), String> {
        *drawn += u64::from(wide) * u64::from(tall);
        match *drawn > MOST_DRAWN {
            true => Err(format!(
                "its copies draw more than {MOST_DRAWN} pixels: space them by a wider `step`, or \
                 have fewer"
            )),
            false => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An area's rows, `#` where it holds.
    fn rows(area: &Area) -> Vec<String> {
        let rows = area.holds.chunks(area.size[0] as usize);
        let text = |row: &[bool]| {
            row.iter()
                .map(|&held| if held { '#' } else { '.' })
                .collect()
        };
        rows.map(text).collect()
    }

    /// An ellipse fills its size to every side, and is the same to all of them.
    #[test]
    fn an_ellipse_fills_its_size() {
        assert_eq!(
            rows(&Area::sized([5, 5], true)),
            [".###.", "#####", "#####", "#####", ".###."]
        );
        assert_eq!(
            rows(&Area::sized([8, 4], true)),
            [".######.", "########", "########", ".######."]
        );
        for size in [[1, 1], [2, 9], [31, 14], [512, 512]] {
            let area = Area::sized(size, true);
            let [wide, tall] = size.map(|side| side as usize);
            let holds = |x: usize, y: usize| area.holds[y * wide + x];
            assert!((0..wide).any(|x| holds(x, 0)) && (0..tall).any(|y| holds(0, y)));
            for y in 0..tall {
                for x in 0..wide {
                    assert_eq!(holds(x, y), holds(wide - 1 - x, y));
                    assert_eq!(holds(x, y), holds(x, tall - 1 - y));
                }
            }
        }
    }

    /// Points are a shape's corners, whose pixels it holds. A line through the same ones is its rim.
    #[test]
    fn points_are_corners_or_a_line() {
        let shown = |points: &[[i32; 2]], wide| rows(&Area::through(points, wide).expect("drawn"));
        let vee = [[0, 0], [6, 0], [3, 3]];
        assert_eq!(
            shown(&vee, None),
            ["#######", ".#####.", "..###..", "...#..."]
        );
        assert_eq!(
            shown(&[[0, 0], [3, 3], [6, 0]], Some(1)),
            ["#.....#", ".#...#.", "..#.#..", "...#..."]
        );
        // A notch cut into a square, and points left of and above the first.
        assert_eq!(
            shown(&[[0, 0], [2, 2], [4, 0], [4, 4], [0, 4]], None),
            ["#...#", "##.##", "#####", "#####", "#####"]
        );
        let left = Area::through(&[[1, 0], [-2, -1]], None).expect("a line");
        assert_eq!((left.from, left.size), ([-2, -1], [4, 2]));
        // A bend of a thick line has its corner.
        assert_eq!(
            shown(&[[0, 2], [2, 2], [2, 0]], Some(2)),
            ["..##", "..##", "####", "####"]
        );
        let why = |points: &[[i32; 2]], wide| Area::through(points, wide).err().expect("refused");
        assert!(why(&[[1, 1]], None).contains("2 or more, not 1"));
        assert!(why(&[[0, 0], [i32::MAX, 0]], None).contains("past 512 a side"));
        assert!(why(&[[0, 0], [1, 0]], Some(0)).contains("`wide` is 1 to 512"));
    }

    /// The same seed and place choose the same picture everywhere, and each is chosen about as often.
    #[test]
    fn chances_are_the_seeds() {
        let spread = |seed| Spread {
            step: None,
            shift: 0,
            jitter: [1, 2],
            seed,
        };
        let sizes = [[3, 2]; 3];
        let row = |seed| {
            let copies = spread(seed).times(&sizes, [8, 1]).expect("laid");
            copies.iter().map(|copy| copy.of).collect::<Vec<_>>()
        };
        assert_eq!(row(0), row(0));
        assert_ne!(row(0), row(1));
        let copies = spread(7).times(&sizes, [30, 30]).expect("laid");
        for of in 0..3 {
            let many = copies.iter().filter(|copy| copy.of == of).count();
            assert!((250..350).contains(&many), "{many} of {of}");
        }
        for (at, copy) in copies.iter().enumerate() {
            let [across, down] = [
                copy.at[0] - at as i64 % 30 * 3,
                copy.at[1] - at as i64 / 30 * 2,
            ];
            assert!(across.abs() <= 1 && down.abs() <= 2);
        }
    }
}
