//! The part of a cell that a model's poses are drawn in, the same whatever cell it's laid in.
//!
//! A sheet's cells take the size its largest model needs. Each model is drawn in windows of its own
//! instead, on the pixels it would cover there, so its cells depend on it and the bake alone.

use gg_core::Result;
use gg_core::math::Vec2;
use gg_renderer::Viewpoint;

use super::{Extent, MOST_SHEET, SAMPLES, Sampler, Shape, frame_viewpoint};

/// The pixels that every cell of a bake lies on, counted from the models' origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Grid {
    pub(super) pixels_per_metre: f32,
    /// What screen y is stretched by.
    pub(super) stretch: f32,
    /// How far across and up its pixel the origin lies, 0 to 1.
    pub(super) phase: [f64; 2],
    /// How far right of the origin the edge of a rendered column is, in columns, 0 to 1.
    pub(super) edge: f64,
}

/// A box of a [`Grid`]'s pixels: how far right of the origin's pixel its left side is and how far
/// above its low side, and its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Window {
    pub(super) left: i32,
    pub(super) low: i32,
    pub(super) size: [u32; 2],
}

impl Window {
    /// The box between `from`, its left and low corner, and `to`: a pixel at least.
    fn between(from: [i32; 2], to: [i32; 2]) -> Self {
        let side = |at: usize| (to[at].saturating_sub(from[at])).max(1) as u32;
        Self {
            left: from[0],
            low: from[1],
            size: [side(0), side(1)],
        }
    }

    /// The first pixel past its right side, and past its top.
    pub(super) fn end(self) -> [i32; 2] {
        let past = |from: i32, side: u32| from.saturating_add_unsigned(side);
        [past(self.left, self.size[0]), past(self.low, self.size[1])]
    }

    /// The part of it within `cell`'s sides and over its bottom. It may rise past its top, which other
    /// models raise.
    pub(super) fn over(self, cell: Self) -> Self {
        let (end, most) = (self.end(), cell.end()[0]);
        let left = self.left.clamp(cell.left, most - 1);
        Self::between([left, self.low.max(cell.low)], [end[0].min(most), end[1]])
    }

    /// It, as far across as `other`.
    pub(super) fn across(self, other: Self) -> Self {
        Self {
            left: other.left,
            size: [other.size[0], self.size[1]],
            ..self
        }
    }
}

/// A window as the renderer draws it.
pub(super) struct Framed {
    pub(super) viewpoint: Viewpoint,
    /// The rendering's size in pixels.
    pub(super) size: [u32; 2],
    pub(super) sampler: Sampler,
}

impl Framed {
    /// How many shots of it the CPU works on while the GPU draws the next: a few, and fewer of a large
    /// one, whose samples take hundreds of megabytes.
    pub(super) fn ahead(&self) -> usize {
        const MOST_SAMPLES: usize = 12 << 20;
        let samples = self.size[0] as usize * self.size[1] as usize;
        (MOST_SAMPLES / samples).clamp(1, 6)
    }
}

impl Grid {
    /// The pixels that hold what's `seen`, with `margin` clear ones round it.
    pub(super) fn window(&self, seen: Extent, margin: u32) -> Window {
        let across = f64::from(self.pixels_per_metre);
        let up = across * f64::from(self.stretch);
        let margin = margin as i32;
        // Casts saturate, as a shape's cell does.
        let floor = |at: f32, scale: f64, phase: f64| {
            ((f64::from(at) * scale + phase).floor() as i32).saturating_sub(margin)
        };
        let ceil = |at: f32, scale: f64, phase: f64| {
            ((f64::from(at) * scale + phase).ceil() as i32).saturating_add(margin)
        };
        let [x, y] = self.phase;
        Window::between(
            [floor(seen.left, across, x), floor(seen.low, up, y)],
            [ceil(seen.right, across, x), ceil(seen.high, up, y)],
        )
    }

    /// `window` for the renderer, showing what lies within `reach` of the origin.
    ///
    /// Rendered columns are counted from the grid's, so a stretched pixel's samples lie the same way
    /// in every window.
    ///
    /// Fails as [`frame_viewpoint`] does.
    pub(super) fn framed(&self, window: Window, reach: f32) -> Result<Framed> {
        let scale = f64::from(self.pixels_per_metre);
        let down = scale * f64::from(self.stretch);
        let per = f64::from(SAMPLES) * f64::from(self.stretch);
        let from = (f64::from(window.left) - self.phase[0]) * per;
        let to = from + f64::from(window.size[0]) * per;
        // Whole columns, but for a part of one that rounding makes.
        let first = (from - self.edge + 1e-3).floor() + self.edge;
        let last = (to - self.edge - 1e-3).ceil() + self.edge;
        let width = (last - first).round().clamp(1.0, f64::from(MOST_SHEET));
        let height = f64::from(window.size[1]);
        let low = f64::from(window.low) - self.phase[1];
        let shape = Shape {
            pixels_per_metre: self.pixels_per_metre,
            cell: window.size,
            middle: Vec2::new(
                ((first + width / 2.0) / (per * scale)) as f32,
                ((low + height / 2.0) / down) as f32,
            ),
            height: (height / down) as f32,
            pivot: Vec2::ZERO,
            origin: [0.0; 2],
        };
        let size = [width as u32, window.size[1] * SAMPLES];
        let (viewpoint, _) = frame_viewpoint(shape, size, reach)?;
        Ok(Framed {
            viewpoint,
            size,
            sampler: Sampler::new(window.size, size[0], self.stretch, from - first),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(left: f32, right: f32, low: f32, high: f32) -> Extent {
        Extent {
            left,
            right,
            low,
            high,
            reach: 2.0,
        }
    }

    /// A window holds what's seen on whole pixels, and its rendering has the origin on a column's edge.
    #[test]
    fn a_window_holds_what_it_shows_on_the_grids_pixels() {
        let grid = Grid {
            pixels_per_metre: 10.0,
            stretch: std::f32::consts::SQRT_2,
            phase: [0.0, 0.0],
            edge: 0.0,
        };
        let window = grid.window(seen(-0.52, 0.11, 0.0, 1.0), 3);
        assert_eq!((window.left, window.low), (-9, -3));
        assert_eq!(window.size, [14, 21]);
        let framed = grid.framed(window, 2.0).expect("frames");
        // 50.9 columns left of the origin and 28.3 right of it.
        assert_eq!(framed.size, [51 + 29, 84]);
        let middle = framed.viewpoint.position;
        let column = 1.0 / (10.0 * 4.0 * f64::from(grid.stretch));
        assert!((middle.x + 40.0 * column - 29.0 * column).abs() < 1e-6);
        assert!((middle.y - 7.5 / (10.0 * f64::from(grid.stretch))).abs() < 1e-6);
    }

    /// A tile's sides and bottom cut a window, and leave a pixel of one past them.
    #[test]
    fn a_window_over_a_cell_keeps_its_top() {
        let cell = Window::between([-8, 0], [8, 16]);
        let over = Window::between([-20, -4], [4, 30]).over(cell);
        assert_eq!((over.left, over.low, over.size), (-8, 0, [12, 30]));
        assert_eq!(over.across(cell).size, [16, 30]);
        for past in [[20, 20], [-30, -30]] {
            let out = Window::between(past, [past[0] + 4, past[1] + 4]).over(cell);
            assert_eq!(out.size[0], 1);
            assert!(out.left >= -8 && out.end()[0] <= 8 && out.low >= 0);
        }
    }
}
