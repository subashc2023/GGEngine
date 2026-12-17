//! Glyphs' fields from their outlines: multi-channel signed distances, and the true one in alpha.
//!
//! The method is Chlumský's ("Shape Decomposition for Multi-channel Distance Fields", 2015). Each
//! smooth run of an outline, from corner to corner, gives its distance to two of a texel's three
//! channels, and runs that meet at a corner share only one. So the channels' median turns sharply
//! there, where one interpolated distance would round the corner off.
//!
//! What's this crate's own, a module each:
//!
//! - `outline`: curves are flattened first, so every step works on straight pieces. What a field
//!   is of is the edge of what the contours fill by the nonzero rule. So contours that overlap, as
//!   variable and composed fonts' do, leave no seams, and corners where they cross are sharp.
//! - `field`: runs near each other are colored apart too, not only those at a corner. So strokes
//!   and gaps thinner than a texel keep both their edges.
//! - `correct`: what the field draws between texels is compared with the outline itself, and a
//!   texel that draws a speck or a notch there gives up its corner.
//!
//! It uses only arithmetic and square roots, which IEEE 754 rounds one way. So a glyph's field is
//! the same on every platform.
//!
//! It's a crate of its own so that development builds compile it optimized, as the workspace's
//! `.cargo/config.toml` says why. A package's optimization level can't be set for one module.

mod correct;
mod field;
mod outline;
pub mod truth;

use gg_core::math::DVec2;

/// A curve of a contour, by its control points, +Y up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Curve {
    /// From the first point to the second.
    Line([DVec2; 2]),
    /// A quadratic Bézier curve.
    Quad([DVec2; 3]),
    /// A cubic Bézier curve.
    Cubic([DVec2; 4]),
}

impl Curve {
    /// Its control points, the ends first and last.
    pub fn points(&self) -> &[DVec2] {
        match self {
            Self::Line(points) => points,
            Self::Quad(points) => points,
            Self::Cubic(points) => points,
        }
    }

    /// It with each control point as `to` maps it.
    #[must_use]
    pub fn map(&self, to: impl FnMut(DVec2) -> DVec2) -> Self {
        match *self {
            Self::Line(points) => Self::Line(points.map(to)),
            Self::Quad(points) => Self::Quad(points.map(to)),
            Self::Cubic(points) => Self::Cubic(points.map(to)),
        }
    }
}

/// The field of one glyph: a cell `size` texels across and up, its rows from the bottom up.
///
/// - `contours` are in texels from the cell's lower left corner. Each is closed: a curve starts
///   where the one before it ends, and the first where the last does. Their points are finite, and
///   `range / 2` or more within the cell.
/// - Each channel holds distances from `-range / 2` outside to `range / 2` inside, as 0 to 255. The
///   median of red, green and blue is the one to draw by. Alpha is the distance to the outline, for
///   what reaches past it, such as a glow.
///
/// A letter 48 texels an em takes about 0.15 ms. `None` for an outline that would take over a
/// thousand times as long as any font's: a crafted one can cross itself at each of its points.
pub fn cell(contours: &[Vec<Curve>], size: [u32; 2], range: f64) -> Option<Vec<[u8; 4]>> {
    let size = [
        usize::try_from(size[0]).ok()?,
        usize::try_from(size[1]).ok()?,
    ];
    let texels = size[0].checked_mul(size[1])?;
    let checks = texels.checked_mul(correct::CHECKS * correct::CHECKS)?;
    let mut work = Work(MOST_WORK);
    work.take(texels)?;
    work.take(checks)?;
    let contours = outline::flatten(contours)?;
    work.sweep(contours.iter().flatten(), size)?;
    let inside = outline::fill(&contours, size, 1)?;
    let checked = outline::fill(&contours, size, correct::CHECKS)?;
    let runs = field::runs(outline::union(contours, &mut work)?);
    work.sweep(runs.iter().flat_map(|run| &run.pieces), size)?;
    work.take(runs.len().checked_mul(texels)?)?;
    let mut texels = field::texels(&runs, size, range, &inside);
    correct::correct(&mut texels, size, range, &runs, &checked);
    Some(texels)
}

/// The most steps a glyph may take, each a few nanoseconds: a second or two.
const MOST_WORK: usize = 1 << 29;

/// The most pieces a glyph's outline may be flattened and cut into, some 64 bytes each.
const MOST_PIECES: usize = 1 << 17;

/// The steps left for a glyph, counted before they're taken.
struct Work(usize);

impl Work {
    /// Takes `steps`. `None` if there aren't as many left.
    fn take(&mut self, steps: usize) -> Option<()> {
        self.0 = self.0.checked_sub(steps)?;
        Some(())
    }

    /// Takes as many as going over the rows near each of `pieces` does, in a cell of `size`.
    fn sweep<'a>(
        &mut self,
        pieces: impl Iterator<Item = &'a outline::Piece>,
        [width, height]: [usize; 2],
    ) -> Option<()> {
        for piece in pieces {
            let rows = ((piece.to.y - piece.from.y).abs() as usize).saturating_add(16);
            self.take(rows.min(height).checked_mul(width)?)?;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod bounds_tests {
    use super::*;

    /// Oversized or overflowing cell dimensions return `None` before any allocation.
    #[test]
    fn oversized_cell_dimensions_return_none_without_allocating() {
        assert_eq!(cell(&[], [u32::MAX, u32::MAX], 8.0), None);
        assert_eq!(cell(&[], [100_000, 100_000], 8.0), None);
        assert_eq!(cell(&[], [1, u32::MAX], 8.0), None);
        assert_eq!(outline::fill(&[], [usize::MAX, 2], 1), None);
        assert_eq!(
            outline::fill(&[], [usize::MAX / 2, 1], correct::CHECKS),
            None
        );
    }
}
