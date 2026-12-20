//! The play area framed in the view, and zoomed.
//!
//! While the view sees through the game's camera, the game renders as its window would show it: at
//! its window's shape, laying out its UI in its window's points ([`gg_api::Status::window`]). The
//! view shows that frame fitted inside it and centered, with the clear color round it. So the
//! panels round the view never cut the play area off.
//!
//! - Cmd+scroll (Ctrl+scroll off macOS) or a touchpad's pinch zooms about the cursor. The game
//!   doesn't get them while the view is framed.
//! - Zoomed past the view, the frame keeps the view filled: the point under the cursor stays put
//!   until an edge of the frame reaches the view's.
//! - The zoom's readout, at the view's bottom right, says the frame's size against the size that
//!   fits the view (`100%` fitted). A click on it fits the frame again.
//! - The game renders at the size the frame shows, so a fitted frame shows pixel for pixel even in
//!   a view larger than the window's own pixels. Zoomed past both the fit and the window's own
//!   pixels, it renders no larger, and its pixels grow.

use gg_api::view::MAX_SIDE;

/// The least and most zoom, as the frame's size over the size that fits the view.
pub const ZOOMS: [f64; 2] = [0.1, 32.0];

/// The zoom's step per wheel line, as the editor's camera dollies ([`crate::camera`]).
pub const STEP: f64 = 1.1;

/// How the frame is zoomed and where it's looked at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    /// The frame's size over the size that fits the view, within [`ZOOMS`].
    by: f64,
    /// The frame's point at the view's middle, as a share of the frame across and down.
    middle: [f64; 2],
}

impl Default for Zoom {
    /// Fitted.
    fn default() -> Self {
        Self {
            by: 1.0,
            middle: [0.5, 0.5],
        }
    }
}

/// Where the frame shows in the view, and what the game renders it at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    /// The frame's top left from the view's, in pixels. Negative where it's cut off.
    pub at: [i32; 2],
    /// How large the frame shows, in pixels. Neither side is 0.
    pub shown: [u32; 2],
    /// How large the game renders it, in pixels. Neither side is 0, nor more than [`MAX_SIDE`].
    pub size: [u32; 2],
    /// The game's pixels per point: those `size` gives each of the window's points.
    pub scale: f32,
}

impl Zoom {
    /// Whether the frame fits the view.
    pub fn fits(&self) -> bool {
        *self == Self::default()
    }

    /// Fits the frame to the view again.
    pub fn fit(&mut self) {
        *self = Self::default();
    }

    /// Where a window `window` points in size shows in a view `view` pixels in size, with the
    /// editor at `scale` pixels a point.
    ///
    /// `None` while either has no area.
    pub fn placed(&self, view: [u32; 2], window: [u32; 2], scale: f32) -> Option<Placed> {
        if view.contains(&0) || window.contains(&0) {
            return None;
        }
        let [view_f, window_f] = [view, window].map(|size| size.map(f64::from));
        let fit = (view_f[0] / window_f[0]).min(view_f[1] / window_f[1]);
        let shown_scale = fit * self.by;
        let shown = window_f.map(|side| (side * shown_scale).round().max(1.0) as u32);
        // Rendered as shown up to the larger of the fit and the window's own pixels, and within
        // the largest frame. A fitted view stays at its own pixels; Game render scale lowers it.
        let mut rendered_scale = shown_scale.min(fit.max(f64::from(scale)));
        let most = window_f[0].max(window_f[1]) * rendered_scale;
        if most > f64::from(MAX_SIDE) {
            rendered_scale *= f64::from(MAX_SIDE) / most;
        }
        let size = if rendered_scale == shown_scale {
            shown
        } else {
            window_f.map(|side| ((side * rendered_scale).round() as u32).clamp(1, MAX_SIDE))
        };
        let at = [0, 1].map(|axis| {
            let [view, shown] = [view[axis], shown[axis]].map(i64::from);
            let at = if shown <= view {
                (view - shown) / 2
            } else {
                let middle = view as f64 / 2.0 - self.middle[axis] * shown as f64;
                (middle.round() as i64).clamp(view - shown, 0)
            };
            at as i32
        });
        Some(Placed {
            at,
            shown,
            size,
            scale: rendered_scale as f32,
        })
    }

    /// Zooms by `factor` about `cursor`, in pixels from the view's top left, as [`placed`]
    /// places the frame for the same `view`, `window` and `scale`.
    ///
    /// The frame's point under the cursor stays there, unless the frame would then leave part of
    /// the view empty.
    ///
    /// [`placed`]: Self::placed
    pub fn zoom(
        &mut self,
        factor: f64,
        cursor: [f64; 2],
        view: [u32; 2],
        window: [u32; 2],
        scale: f32,
    ) {
        let Some(before) = self.placed(view, window, scale) else {
            return;
        };
        let under = [0, 1].map(|axis| {
            (cursor[axis] - f64::from(before.at[axis])) / f64::from(before.shown[axis])
        });
        let by = (self.by * factor).clamp(ZOOMS[0], ZOOMS[1]);
        let grown = by / self.by;
        self.by = by;
        // Where the frame's top left goes to keep `under` at the cursor, then the share at the
        // view's middle that puts it there.
        for axis in 0..2 {
            let shown = f64::from(before.shown[axis]) * grown;
            let at = cursor[axis] - under[axis] * shown;
            self.middle[axis] = (f64::from(view[axis]) / 2.0 - at) / shown;
        }
        // As placed: a frame's edge stops at the view's.
        if let Some(after) = self.placed(view, window, scale) {
            self.middle = [0, 1].map(|axis| {
                let shown = f64::from(after.shown[axis]);
                (f64::from(view[axis]) / 2.0 - f64::from(after.at[axis])) / shown
            });
        }
    }

    /// The frame's zoom relative to the size that fits the view (`1.0` when fitted).
    pub fn by(&self) -> f64 {
        self.by
    }
}

/// Converts the main window's pixels to those of the frame the game rendered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placing {
    /// The frame's top left in the main window's pixels.
    origin: [f64; 2],
    /// The frame's pixels per main window pixel, across and down.
    scale: [f64; 2],
}

impl Placing {
    /// A frame shown a pixel each from the view's top left, at `origin` in the main window.
    pub fn unscaled(origin: [u32; 2]) -> Self {
        Self {
            origin: origin.map(f64::from),
            scale: [1.0, 1.0],
        }
    }

    /// A frame `size` pixels in size, placed by `placed` in the view at `origin`, or shown a pixel
    /// each from the view's top left for `None`.
    pub fn of(origin: [u32; 2], placed: Option<([i32; 2], [u32; 2])>, size: [u32; 2]) -> Self {
        let Some((at, shown)) = placed else {
            return Self::unscaled(origin);
        };
        Self {
            origin: [0, 1].map(|axis| f64::from(origin[axis]) + f64::from(at[axis])),
            scale: [0, 1].map(|axis| f64::from(size[axis]) / f64::from(shown[axis])),
        }
    }

    /// `at`, in the main window's pixels, in the frame's.
    pub fn at(&self, at: [f64; 2]) -> [f64; 2] {
        [0, 1].map(|axis| (at[axis] - self.origin[axis]) * self.scale[axis])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: [u32; 2] = [1280, 720];

    #[test]
    fn a_frame_fits_the_view_centered_and_renders_as_shown() {
        let placed = Zoom::default().placed([1000, 800], WINDOW, 2.0);
        assert_eq!(
            placed,
            Some(Placed {
                at: [0, 118],
                shown: [1000, 563],
                size: [1000, 563],
                scale: 1000.0 / 1280.0,
            })
        );
        let tall = Zoom::default()
            .placed([400, 900], WINDOW, 2.0)
            .expect("placed");
        assert_eq!((tall.at, tall.shown), ([0, 337], [400, 225]));
        assert_eq!(Zoom::default().placed([0, 900], WINDOW, 2.0), None);
    }

    #[test]
    fn a_view_larger_than_the_window_renders_at_its_fitted_pixels() {
        // Fitted in a view larger than the window's own pixels: 1:1 pixels, not capped to WINDOW.
        let fitted_zoom = Zoom::default();
        assert_eq!(fitted_zoom.by(), 1.0);
        let fitted = fitted_zoom
            .placed([2560, 1440], WINDOW, 1.0)
            .expect("placed");
        assert_eq!(
            fitted,
            Placed {
                at: [0, 0],
                shown: [2560, 1440],
                size: [2560, 1440],
                scale: 2.0,
            }
        );
        // Same at a non-integer display scale and letterboxed aspect (e.g. 4K at 150%).
        let hidpi = Zoom::default()
            .placed([2227, 1400], WINDOW, 1.5)
            .expect("placed");
        assert_eq!(hidpi.size, hidpi.shown);
        assert_eq!(hidpi.size, [2227, 1253]);
        assert_eq!(hidpi.scale, 2227.0 / 1280.0);
        // Zoomed past that fit, it renders at the fitted size and its pixels grow.
        let mut zoom = Zoom::default();
        zoom.zoom(2.0, [1280.0, 720.0], [2560, 1440], WINDOW, 1.0);
        let zoomed_in = zoom.placed([2560, 1440], WINDOW, 1.0).expect("placed");
        assert_eq!(zoom.by(), 2.0);
        assert_eq!(zoomed_in.shown, [5120, 2880]);
        assert_eq!(zoomed_in.size, [2560, 1440]);
        assert_eq!(zoomed_in.scale, 2.0);
        // Zoomed out below the fit, it renders at the shown size.
        let mut zoom = Zoom::default();
        zoom.zoom(0.5, [1280.0, 720.0], [2560, 1440], WINDOW, 1.0);
        let zoomed_out = zoom.placed([2560, 1440], WINDOW, 1.0).expect("placed");
        assert_eq!(zoom.by(), 0.5);
        assert_eq!(zoomed_out.shown, [1280, 720]);
        assert_eq!(zoomed_out.size, [1280, 720]);
        assert_eq!(zoomed_out.scale, 1.0);
        // A view past MAX_SIDE still clamps within MAX_SIDE.
        let huge = Zoom::default()
            .placed([10_000, 6_000], WINDOW, 1.0)
            .expect("placed");
        assert_eq!(huge.size, [MAX_SIDE, 4608]);
    }

    #[test]
    fn zoomed_past_the_windows_pixels_it_renders_no_larger() {
        let mut zoom = Zoom::default();
        zoom.zoom(4.0, [500.0, 400.0], [1000, 800], WINDOW, 1.0);
        let placed = zoom.placed([1000, 800], WINDOW, 1.0).expect("placed");
        assert_eq!(placed.shown, [4000, 2250]);
        assert_eq!(placed.size, WINDOW);
        assert_eq!(placed.scale, 1.0);
        assert_eq!(zoom.by(), 4.0);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor_until_an_edge_meets_the_views() {
        let view = [1000, 800];
        let mut zoom = Zoom::default();
        let before = zoom.placed(view, WINDOW, 2.0).expect("placed");
        let cursor = [700.0, 500.0];
        let placing = Placing::of([0, 0], Some((before.at, before.shown)), before.size);
        let under = placing.at(cursor);
        zoom.zoom(2.0, cursor, view, WINDOW, 2.0);
        let after = zoom.placed(view, WINDOW, 2.0).expect("placed");
        let placing = Placing::of([0, 0], Some((after.at, after.shown)), after.size);
        let still = placing.at(cursor).map(|at| at / 2.0);
        for axis in 0..2 {
            assert!(
                (still[axis] - under[axis]).abs() < 1.0,
                "{still:?} {under:?}"
            );
        }
        // Zoomed in at the top left corner, the frame's top left stays at the view's.
        let mut zoom = Zoom::default();
        zoom.zoom(3.0, [0.0, 0.0], view, WINDOW, 2.0);
        let corner = zoom.placed(view, WINDOW, 2.0).expect("placed");
        assert_eq!(corner.at, [0, 0]);
        // Back out, it fits and centers again.
        zoom.zoom(1.0 / 3.0, [0.0, 0.0], view, WINDOW, 2.0);
        assert_eq!(zoom.placed(view, WINDOW, 2.0), Some(before));
        assert!(!Zoom { by: 1.5, ..zoom }.fits());
    }

    #[test]
    fn the_zoom_stays_within_its_bounds() {
        let mut zoom = Zoom::default();
        for _ in 0..100 {
            zoom.zoom(STEP, [10.0, 10.0], [800, 600], WINDOW, 2.0);
        }
        assert_eq!(zoom.by, ZOOMS[1]);
        let placed = zoom.placed([800, 600], WINDOW, 2.0).expect("placed");
        assert!(placed.size.iter().all(|&side| side <= MAX_SIDE));
        for _ in 0..200 {
            zoom.zoom(1.0 / STEP, [10.0, 10.0], [800, 600], WINDOW, 2.0);
        }
        assert_eq!(zoom.by, ZOOMS[0]);
    }

    #[test]
    fn placing_converts_the_windows_pixels_to_the_frames() {
        let placing = Placing::of([100, 50], Some(([10, -20], [640, 360])), [1280, 720]);
        assert_eq!(placing.at([110.0, 30.0]), [0.0, 0.0]);
        assert_eq!(placing.at([430.0, 210.0]), [640.0, 360.0]);
        assert_eq!(
            Placing::of([100, 50], None, [9, 9]).at([101.0, 52.0]),
            [1.0, 2.0]
        );
    }
}
