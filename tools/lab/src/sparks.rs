//! Sparks: lone pixels far brighter than what's round them, where the traced light has none. A
//! block's mean spreads one over 64 pixels, so the [scores](mod@crate::score) hardly see it.

use crate::score::{LUMA, finite, floor};
use crate::{Image, Surfaces, each_row};

/// How far round a pixel its surroundings go: 5 by 5 pixels in all.
const ROUND: usize = 2;

/// How many times the median round it a spark is at least.
const BRIGHTER: f32 = 3.0;

/// How many of `realtime`'s pixels that show `surfaces` are sparks, in 10,000.
///
/// - A spark is over 3 times as bright as the median of the 5 by 5 pixels round it, and by more than
///   1% of the view's mean traced light.
/// - What's as lone in `traced`, there or a pixel away, is a highlight or a thin thing, not a spark.
///
/// Fails if the sizes differ, no light was traced or nothing is drawn.
pub fn sparks(realtime: &Image, traced: &Image, surfaces: &Surfaces) -> Result<f32, String> {
    for image in [realtime, traced] {
        surfaces.fits(image.size)?;
    }
    let width = realtime.size[0] as usize;
    let drawn = (0..realtime.pixels.len())
        .filter(|&at| surfaces.draws(at))
        .count();
    if drawn == 0 {
        return Err("nothing is drawn".to_owned());
    }
    let [ours, theirs] = [realtime, traced].map(|image| -> Vec<f32> {
        image
            .pixels
            .iter()
            .map(|&light| finite(light).dot(LUMA))
            .collect()
    });
    let floor = floor(theirs.iter().copied())?;
    let [ours, theirs] = [ours, theirs].map(|lit| lone(&lit, width, floor));
    let known = |at: usize| round(at, width, theirs.len(), 1).any(|near| theirs[near]);
    let sparks = (0..ours.len()).filter(|&at| ours[at] && surfaces.draws(at) && !known(at));
    Ok(sparks.count() as f32 * 10_000.0 / drawn as f32)
}

/// Which pixels of `lit`, rows of `width`, are far brighter than the median round them.
fn lone(lit: &[f32], width: usize, floor: f32) -> Vec<bool> {
    let mut lone = vec![false; lit.len()];
    each_row(&mut lone, width, |y, row| {
        let mut near = Vec::with_capacity((2 * ROUND + 1).pow(2));
        for (x, lone) in row.iter_mut().enumerate() {
            let own = lit[y * width + x];
            near.clear();
            near.extend(round(y * width + x, width, lit.len(), ROUND).map(|at| lit[at]));
            let middle = near.len() / 2;
            let (_, &mut median, _) = near.select_nth_unstable_by(middle, f32::total_cmp);
            *lone = own > BRIGHTER * median + floor;
        }
    });
    lone
}

/// The pixels within `reach` of the one at `at`, that one among them, in an image of `count` pixels
/// in rows of `width`.
fn round(at: usize, width: usize, count: usize, reach: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (at % width, at / width);
    let rows = y.saturating_sub(reach)..(y + reach + 1).min(count / width);
    let columns = x.saturating_sub(reach)..(x + reach + 1).min(width);
    rows.flat_map(move |y| columns.clone().map(move |x| y * width + x))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lone bright pixel counts, and neither one that the traced light shows too, a pixel away,
    /// nor an edge, nor one where nothing is drawn.
    #[test]
    fn lone_bright_pixels_are_sparks() {
        let size = [80, 40];
        let lit = |bright: &[([u32; 2], f32)]| {
            let of = |at: u32| if at % 80 < 40 { 0.1 } else { 1.0 };
            let mut image = Image {
                size,
                pixels: (0..80 * 40).map(|at| [of(at); 3]).collect(),
            };
            for &([x, y], light) in bright {
                image.pixels[(y * 80 + x) as usize] = [light; 3];
            }
            image
        };
        let drawn = Image {
            size,
            pixels: (0..80 * 40)
                .map(|at| [if at < 80 * 24 { 1.0 } else { 0.0 }; 3])
                .collect(),
        };
        let surfaces = Surfaces::of(&drawn, &drawn, &drawn).expect("one size");
        let traced = lit(&[([10, 10], 5.0)]);
        let of = |bright| sparks(&lit(bright), &traced, &surfaces).expect("comparable");
        let one = 10_000.0 / (80.0 * 24.0);
        for (bright, count) in [
            (&[][..], 0.0),
            (&[([20, 10], 0.5)], 1.0),
            (&[([20, 10], 0.5), ([0, 0], 0.9), ([60, 9], 4.0)], 3.0),
            (&[([20, 10], 0.25)], 0.0),
            (&[([11, 9], 5.0)], 0.0),
            (&[([20, 30], 5.0)], 0.0),
        ] {
            let told = of(bright);
            assert!((told - count * one).abs() < 1e-3, "{bright:?}: {told}");
        }
    }
}
