//! What an outline covers, by winding number, which tests hold fields to.
//!
//! It shares nothing with the generator except [`Curve`], an outline's control points. It neither
//! flattens curves nor measures distances.

use gg_core::math::DVec2;

use crate::Curve;

/// Rows sampled in a pixel. Each is covered exactly across.
const ROWS: usize = 16;

/// A part of a curve that only rises or only falls.
struct Part {
    curve: Curve,
    /// Its parameters and heights, at the part's start then its end.
    t: [f64; 2],
    y: [f64; 2],
}

/// The point at `t` of `curve`, by de Casteljau's construction.
fn at(curve: &Curve, t: f64) -> DVec2 {
    let mix = |a: DVec2, b: DVec2| a * (1.0 - t) + b * t;
    match *curve {
        Curve::Line([a, b]) => mix(a, b),
        Curve::Quad([a, b, c]) => mix(mix(a, b), mix(b, c)),
        Curve::Cubic([a, b, c, d]) => {
            let (first, second, third) = (mix(a, b), mix(b, c), mix(c, d));
            mix(mix(first, second), mix(second, third))
        }
    }
}

/// Where between its ends `curve` turns from rising to falling or back, in order.
fn turns(curve: &Curve) -> Vec<f64> {
    // Its rise over `t`, as `a t² + b t + c`.
    let [a, b, c] = match *curve {
        Curve::Line(_) => return Vec::new(),
        Curve::Quad([p, q, r]) => [0.0, r.y - 2.0 * q.y + p.y, q.y - p.y],
        Curve::Cubic([p, q, r, s]) => {
            let (first, second, third) = (q.y - p.y, r.y - q.y, s.y - r.y);
            [first - 2.0 * second + third, 2.0 * (second - first), first]
        }
    };
    // A root that isn't there is infinite or not a number, so it's in no range.
    let half = -0.5 * (b + (b * b - 4.0 * a * c).sqrt().copysign(b));
    let mut turns = vec![half / a, c / half];
    turns.retain(|turn| *turn > 0.0 && *turn < 1.0);
    turns.sort_by(f64::total_cmp);
    turns
}

/// How much of each pixel of an image `width` by `height` closed `contours` cover by the nonzero
/// rule, its rows from the bottom up.
///
/// `place` maps an outline's point to pixels from the image's lower left corner.
pub fn coverage(
    contours: &[Vec<Curve>],
    place: impl Fn(DVec2) -> DVec2,
    [width, height]: [usize; 2],
) -> Vec<f32> {
    let mut parts = Vec::new();
    for curve in contours.iter().flatten() {
        let curve = curve.map(&place);
        let mut from = 0.0;
        for to in turns(&curve).into_iter().chain([1.0]) {
            let t = [from, to];
            let y = t.map(|t| at(&curve, t).y);
            parts.push(Part { curve, t, y });
            from = to;
        }
    }
    let mut covered = vec![0.0; width * height];
    let mut crossings = Vec::new();
    for row in 0..height * ROWS {
        let y = (row as f64 + 0.5) / ROWS as f64;
        crossings.clear();
        for part in &parts {
            let [below, above] = part.y.map(|end| end <= y);
            if below == above {
                continue;
            }
            let [mut from, mut to] = part.t;
            for _ in 0..48 {
                let middle = 0.5 * (from + to);
                match (at(&part.curve, middle).y <= y) == below {
                    true => from = middle,
                    false => to = middle,
                }
            }
            crossings.push((at(&part.curve, from).x, if below { 1 } else { -1 }));
        }
        crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
        let pixels = &mut covered[row / ROWS * width..][..width];
        let mut winding = 0;
        for pair in crossings.windows(2) {
            winding += pair[0].1;
            if winding == 0 {
                continue;
            }
            let [from, to] = [pair[0].0, pair[1].0].map(|x| x.clamp(0.0, width as f64));
            for (pixel, covered) in pixels.iter_mut().enumerate().skip(from as usize) {
                let (left, right) = (from.max(pixel as f64), to.min(pixel as f64 + 1.0));
                if right <= left {
                    break;
                }
                *covered += (right - left) as f32 / ROWS as f32;
            }
        }
    }
    covered
}
