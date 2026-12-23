//! How far shapes reach, which sets a model's step.
//!
//! A shape's own box holds it, and may be far larger: what's cut keeps the box of the whole, and what's
//! turned has the box round a turned box. So its sides are looked for, in ever smaller boxes, by the
//! bounds that say where its surface may be.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use gg_core::math::Vec3;

use crate::shape::{Shape, long};
use crate::{THREADS, spread};

/// How finely a side is looked for, as a share of the shapes' longest.
const FINE: f32 = 1.0 / 256.0;

/// Corners of a box.
type Corners = (Vec3, Vec3);

fn longest((low, high): Corners) -> f32 {
    (high - low).max_element()
}

/// Corners of the box round `shapes`' own.
fn whole(shapes: &[&Shape]) -> Corners {
    let boxes = shapes.iter().map(|shape| shape.bounds());
    boxes.fold(
        (Vec3::INFINITY, Vec3::NEG_INFINITY),
        |(low, high), (from, to)| (low.min(from), high.max(to)),
    )
}

/// Corners of the box round what shows of `shapes`, a few hundredths of its longest side too far out at
/// most.
pub(crate) fn measured(shapes: &[&Shape]) -> Corners {
    let whole = whole(shapes);
    if shapes.iter().all(|shape| shape.is_snug()) {
        return whole;
    }
    let mut found = whole;
    loop {
        let fine = longest(found) * FINE;
        let ends = spread(6, THREADS, |side| {
            let (axis, way) = (side / 2, [-1.0, 1.0][side % 2]);
            way * farthest(shapes, found, axis, way, fine)
        });
        let next = (
            Vec3::new(ends[0], ends[2], ends[4]),
            Vec3::new(ends[1], ends[3], ends[5]),
        );
        // Nothing found is nothing that shows, whose own box says as much as is known.
        if !(longest(next).is_finite() && longest(next) > 0.0) {
            return whole;
        }
        // One far smaller than where it was looked for is looked for again, as finely as it's large.
        if longest(next) > longest(found) * 0.7 {
            return next;
        }
        found = next;
    }
}

/// How far along `axis`, or the other `way` along it for -1, the farthest of `shapes` reaches in a box.
fn farthest(shapes: &[&Shape], (low, high): Corners, axis: usize, way: f32, fine: f32) -> f32 {
    let end = |(low, high): Corners| if way > 0.0 { high[axis] } else { -low[axis] };
    let within = |shape: &Shape| {
        let (from, to) = shape.bounds();
        (from.max(low), to.min(high))
    };
    let mut order: Vec<&Shape> = shapes.to_vec();
    order.sort_by(|a, b| end(within(b)).total_cmp(&end(within(a))));
    let mut most = f32::NEG_INFINITY;
    for shape in order {
        let own = within(shape);
        // Those left end no farther than their boxes.
        if end(own) <= most {
            break;
        }
        if own.0.cmpgt(own.1).any() {
            continue;
        }
        most = most.max(if shape.is_snug() {
            end(own)
        } else {
            reach(shape, own, &end, fine)
        });
    }
    most
}

/// A box by its end, the farthest first, and of those as far the last cut, which is the smallest.
struct Far {
    end: f32,
    cut: usize,
    within: Corners,
    shape: Shape,
}

impl Ord for Far {
    fn cmp(&self, other: &Self) -> Ordering {
        self.end
            .total_cmp(&other.end)
            .then(self.cut.cmp(&other.cut))
    }
}

impl PartialOrd for Far {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Far {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Far {}

/// The `end` of the last box of about `fine` that `shape`'s surface may cross, of those `within` one.
fn reach(shape: &Shape, within: Corners, end: &impl Fn(Corners) -> f32, fine: f32) -> f32 {
    let mut cut = 0;
    let mut boxes = BinaryHeap::from([Far {
        end: end(within),
        cut,
        within,
        shape: shape.clone(),
    }]);
    while let Some(far) = boxes.pop() {
        let (low, high) = far.within;
        let size = high - low;
        if size.max_element() <= fine {
            return far.end;
        }
        let widest = (0..3).fold(0, |most, at| if size[at] > size[most] { at } else { most });
        let middle = (low[widest] + high[widest]) / 2.0;
        let (mut under, mut over) = (high, low);
        under[widest] = middle;
        over[widest] = middle;
        for within in [(low, under), (over, high)] {
            let half = (within.1 - within.0) / 2.0;
            let (near, least, most) = far.shape.near(within.0 + half, long(half));
            if least <= 0.0 && most >= 0.0 {
                cut += 1;
                boxes.push(Far {
                    end: end(within),
                    cut,
                    within,
                    shape: near,
                });
            }
        }
    }
    f32::NEG_INFINITY
}
