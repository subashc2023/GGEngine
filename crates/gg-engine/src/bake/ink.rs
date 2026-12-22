//! The lines a bake draws round shapes, found in the samples a cell averages.

/// Lines round shapes: outside their silhouettes, and where their surfaces fold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ink {
    /// sRGB-encoded.
    pub color: [u8; 3],
    /// The outline's width, in the sheet's pixels.
    pub width: f32,
    /// How much of a fold's color the ink takes, 0 to 1.
    pub creases: f32,
}

/// The widest an outline is, in the sheet's pixels.
pub(super) const MOST: f32 = 16.0;

/// The cosine of the least turn between neighboring samples' normals that is a fold: 40°.
const FOLD: f32 = 0.766;

/// A fold's line, as a share of the outline's width, each side of the fold.
const CREASE: f32 = 0.35;

/// Which samples a cell's ink covers.
pub(super) struct Lines {
    /// Uncovered samples in the outline.
    pub(super) outline: Vec<bool>,
    /// Covered samples in a fold's line.
    pub(super) creases: Vec<bool>,
}

impl Ink {
    /// The ink of an image `width` samples across, `per` of which make a sheet's pixel, across
    /// then down.
    ///
    /// `covered` says which samples a shape covers and `normal` gives a covered sample's normal.
    /// If it `wraps`, the image's sides meet.
    pub(super) fn lines(
        &self,
        covered: &[bool],
        normal: impl Fn(usize) -> [f32; 3],
        width: usize,
        per: [f32; 2],
        wraps: bool,
    ) -> Lines {
        let mut outline = vec![false; covered.len()];
        if self.width > 0.0 {
            // From a sample's middle to the shape's edge is half a sample less.
            let near = within(covered, width, per, self.width + 0.5 / per[1], wraps);
            for ((line, near), covered) in outline.iter_mut().zip(near).zip(covered) {
                *line = near && !covered;
            }
        }
        let mut creases = vec![false; covered.len()];
        if self.creases > 0.0 {
            let mut folds = vec![false; covered.len()];
            for (at, &is) in covered.iter().enumerate() {
                if !is {
                    continue;
                }
                let right = ((at + 1) % width != 0).then_some(at + 1);
                let below = Some(at + width).filter(|&below| below < covered.len());
                for near in [right, below].into_iter().flatten() {
                    if covered[near] {
                        let (a, b) = (normal(at), normal(near));
                        let turn = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
                        if turn < FOLD {
                            folds[at] = true;
                            folds[near] = true;
                        }
                    }
                }
            }
            let reach = (self.width.max(1.0)) * CREASE;
            let near = within(&folds, width, per, reach, wraps);
            for ((line, near), covered) in creases.iter_mut().zip(near).zip(covered) {
                *line = near && *covered;
            }
        }
        Lines { outline, creases }
    }
}

/// Which samples lie within `reach` pixels of one `set`, `per` samples a pixel across then down.
///
/// Distances are exact: the nearest set sample down each column, then along the row.
fn within(set: &[bool], width: usize, per: [f32; 2], reach: f32, wraps: bool) -> Vec<bool> {
    let height = set.len() / width.max(1);
    // Rows down to the nearest set sample in each column, in pixels, or infinity.
    let mut down = vec![f32::INFINITY; set.len()];
    for x in 0..width {
        let mut since = f32::INFINITY;
        for y in 0..height {
            since = if set[y * width + x] { 0.0 } else { since + 1.0 };
            down[y * width + x] = since;
        }
        since = f32::INFINITY;
        for y in (0..height).rev() {
            since = if set[y * width + x] { 0.0 } else { since + 1.0 };
            let at = &mut down[y * width + x];
            *at = at.min(since) / per[1];
        }
    }
    let far = (reach * per[0]).ceil() as usize;
    let limit = reach * reach;
    let mut near = vec![false; set.len()];
    super::in_rows(&mut near, width, |y, near| {
        let row = &down[y * width..(y + 1) * width];
        if row.iter().all(|&down| down > reach) {
            return;
        }
        for (x, near) in near.iter_mut().enumerate() {
            let meets = |x: usize, across: usize| {
                let across = across as f32 / per[0];
                row[x] * row[x] + across * across <= limit
            };
            *near = (0..=far).any(|across| {
                let left = match x.checked_sub(across) {
                    Some(left) => Some(left),
                    None if wraps => Some((x + width - across % width) % width),
                    None => None,
                };
                let right = match x + across {
                    right if right < width => Some(right),
                    right if wraps => Some(right % width),
                    _ => None,
                };
                [left, right]
                    .into_iter()
                    .flatten()
                    .any(|x| meets(x, across))
            });
        }
    });
    near
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: Ink = Ink {
        color: [0; 3],
        width: 2.0,
        creases: 1.0,
    };

    /// An outline is as wide as asked on every side, round at corners, and leaves the shape alone.
    #[test]
    fn an_outline_rounds_a_shape_at_its_width() {
        const SIDE: usize = 40;
        let covered: Vec<bool> = (0..SIDE * SIDE)
            .map(|at| (16..24).contains(&(at % SIDE)) && (16..24).contains(&(at / SIDE)))
            .collect();
        let lines = INK.lines(&covered, |_| [0.0, 0.0, 1.0], SIDE, [4.0, 4.0], false);
        let at = |x: usize, y: usize| lines.outline[y * SIDE + x];
        assert!(
            at(8, 20) && at(31, 20) && at(20, 8) && at(20, 31),
            "2 pixels"
        );
        assert!(!at(7, 20) && !at(32, 20) && !at(20, 7) && !at(20, 32));
        assert!(!at(9, 9), "the corner is round");
        assert!(!at(20, 20), "the shape isn't outline");
        assert!(!lines.creases.contains(&true), "a flat face has no folds");
    }

    /// A shape cut by a side that wraps is outlined on the other.
    #[test]
    fn an_outline_wraps_with_a_strip() {
        const SIDE: usize = 32;
        let covered: Vec<bool> = (0..SIDE * SIDE).map(|at| at % SIDE < 4).collect();
        for wraps in [false, true] {
            let lines = INK.lines(&covered, |_| [0.0, 0.0, 1.0], SIDE, [4.0, 4.0], wraps);
            assert_eq!(lines.outline[SIDE - 1], wraps);
            assert!(lines.outline[4]);
        }
    }

    /// A fold's line follows where the normal turns, inside the shape.
    #[test]
    fn creases_follow_folds() {
        const SIDE: usize = 32;
        let covered = vec![true; SIDE * SIDE];
        let normal = |at: usize| match at % SIDE < 16 {
            true => [-0.8, 0.0, 0.6],
            false => [0.8, 0.0, 0.6],
        };
        let lines = INK.lines(&covered, normal, SIDE, [4.0, 4.0], false);
        assert!(lines.creases[15] && lines.creases[16]);
        assert!(!lines.creases[8] && !lines.creases[24]);
        assert!(!lines.outline.contains(&true));
    }
}
