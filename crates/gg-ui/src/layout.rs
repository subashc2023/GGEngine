//! Lays a tree out, and puts what moves where it draws.
//!
//! Package C writes this module. What's here compiles and does nothing: every rectangle is empty.

use gg_core::math::Vec2;

use crate::host::Measure;
use crate::node::Tree;

/// What layout keeps of a tree between its passes and its runs. It's this module's to change.
#[derive(Debug, Default)]
pub(crate) struct Laid {
    /// How far each scroll's children reach along it, so input knows how far it scrolls.
    reach: Vec<f32>,
}

impl Laid {
    /// How far the children of scroll `node` reach along it, gaps and margins included, in canvas
    /// units. The scroll goes as far as this is past its room.
    pub(crate) fn reach(&self, node: u32) -> f32 {
        self.reach.get(node as usize).copied().unwrap_or_default()
    }
}

/// Step 6: writes `base` from the nodes' boxes and texts, in a view of `view` canvas units.
///
/// - `base` goes to `was` first, for nodes that were laid out before.
/// - It reads a text's size and tracking from `shown`, which a transition may be moving.
/// - A node whose life is `Leaving` or `Gone` takes no room, unless it keeps it. A leaving one and
///   what's under it keep their `base`.
/// - Highlights' nodes are laid out in [`Highlight::rect`](crate::node::Highlight), which motion
///   moves, as [`settle`] does again each frame.
pub(crate) fn lay_out(_tree: &mut Tree, _measure: &mut dyn Measure, _view: Vec2) {}

/// Writes `rects`, `clips`, `scales` and `opacities` from `base`, with scrolls, glides, offsets and
/// scales, edges rounded to pixels where nothing moves. `pixel` is the view's pixels in a unit.
///
/// It runs each frame, on the tree and on the leaving one.
pub(crate) fn settle(_tree: &mut Tree, _pixel: f32) {}
