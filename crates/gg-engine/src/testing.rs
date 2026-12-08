//! What the engine's tests share: the world's ([`crate::test_support`]), and the shapes an egui
//! pass paints, in development builds, which have the UI.

#[cfg(feature = "dev")]
use egui::Shape;
#[cfg(feature = "dev")]
use egui::epaint::ClippedShape;

pub(crate) use crate::test_support::*;

/// The shapes a pass's `shapes` paint, in painting order, each [`Shape::Vec`] flattened in place.
#[cfg(feature = "dev")]
pub(crate) fn painted(shapes: &[ClippedShape]) -> Vec<&Shape> {
    fn add<'a>(shape: &'a Shape, painted: &mut Vec<&'a Shape>) {
        match shape {
            Shape::Vec(shapes) => {
                for shape in shapes {
                    add(shape, painted);
                }
            }
            shape => painted.push(shape),
        }
    }
    let mut painted = Vec::new();
    for clipped in shapes {
        add(&clipped.shape, &mut painted);
    }
    painted
}
