//! A view's scores: realtime light against traced light, in linear light, over blocks of 8 by 8
//! pixels.
//!
//! Blocks average out what a pixel's edge, texture and noise add, so the scores are of light, not
//! of sharpness. A pixel that isn't finite counts as black. Blocks black in both images, as where
//! nothing was drawn, don't count.

use gg_core::math::{Vec2, Vec3};

use crate::Image;

/// A block's side, in pixels.
pub const BLOCK: usize = 8;

/// What a block's error is divided by, over its own traced light: this share of the view's mean.
/// So a block in the dark doesn't count for more than an eye would make of it.
const FLOOR: f32 = 0.01;

/// Linear sRGB's luminance, as the shaders' `LUMA`.
pub(crate) const LUMA: Vec3 = Vec3::new(0.2126, 0.7152, 0.0722);

/// How far a view's realtime light is from its traced light.
///
/// An error is a block's `|realtime - traced| / (traced + 1% of the view's mean traced)`, over
/// luminance.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scores {
    /// Realtime's total light over the traced total: 1 where they agree.
    pub light: f32,
    /// The median block's error.
    pub typical: f32,
    /// The errors that three quarters and nine tenths of the blocks are within.
    pub p75: f32,
    pub p90: f32,
    /// The total ratios, as `light`, over the quarter of the blocks with the least traced light,
    /// and the quarter with the most.
    pub dark: f32,
    pub bright: f32,
    /// The median distance between the blocks' chromaticities, in CIE 1976 u'v', where 0.004 is
    /// about what an eye tells apart. Blocks darker than 1% of the mean, of either, don't count.
    pub color: f32,
}

/// `realtime`'s scores against `traced`, or why they can't be compared: their sizes differ, or
/// no light was traced.
pub fn score(realtime: &Image, traced: &Image) -> Result<Scores, String> {
    score_part(realtime, traced, traced)
}

/// [`score`] of a part of a view's light, `whole` being all of its traced light, whose mean the
/// part's errors count against: a part that's next to nothing isn't far off.
///
/// Fails as `score` does.
pub fn score_part(realtime: &Image, traced: &Image, whole: &Image) -> Result<Scores, String> {
    let (ours, theirs) = blocks_of(realtime, traced)?;
    let lit: Vec<f32> = theirs.iter().map(|block| block.dot(LUMA)).collect();
    floor(&lit)?;
    let (whole, _) = blocks_of(whole, traced)?;
    let whole: Vec<f32> = whole.iter().map(|block| block.dot(LUMA)).collect();
    let floor = floor(&whole)?;
    let errors = percentiles(errors(&ours, &theirs, floor));

    let mut darkest: Vec<usize> = (0..lit.len()).collect();
    darkest.sort_by(|&a, &b| lit[a].total_cmp(&lit[b]));
    let ratio = |blocks: &[usize]| {
        let total =
            |of: &[Vec3]| -> f64 { blocks.iter().map(|&at| f64::from(of[at].dot(LUMA))).sum() };
        // A quarter without traced light has no ratio: 1 is no error, which `typical` counts.
        match total(&theirs) {
            traced if traced > 0.0 => (total(&ours) / traced) as f32,
            _ => 1.0,
        }
    };
    let quarter = lit.len().div_ceil(4);

    let colors = ours.iter().zip(&theirs).filter(|(ours, theirs)| {
        // Chromaticity has no meaning without light.
        ours.dot(LUMA) >= floor && theirs.dot(LUMA) >= floor
    });
    let colors = colors.map(|(&ours, &theirs)| chromaticity(ours).distance(chromaticity(theirs)));
    Ok(Scores {
        light: ratio(&darkest),
        typical: errors(0.5),
        p75: errors(0.75),
        p90: errors(0.9),
        dark: ratio(&darkest[..quarter]),
        bright: ratio(&darkest[lit.len() - quarter..]),
        color: percentiles(colors.collect())(0.5),
    })
}

/// The error that noise alone would score as `typical` against `whole`, light traced by `paths`
/// paths a pixel, given `half`, the mean of its first `half_paths`.
///
/// The paths after the first half are independent of them, so the two halves' difference shows
/// each half's noise. It's scaled to what the whole's own noise would be.
///
/// Fails as [`score`] does, and where `half_paths` isn't between 0 and `paths`.
pub fn noise(whole: &Image, paths: u32, half: &Image, half_paths: u32) -> Result<f32, String> {
    if half_paths == 0 || half_paths >= paths {
        return Err(format!("{half_paths} paths aren't a part of {paths}"));
    }
    let (first, whole) = blocks_of(half, whole)?;
    let [paths, first_paths] = [paths, half_paths].map(|paths| paths as f32);
    let rest_paths = paths - first_paths;
    let rest: Vec<Vec3> = (first.iter().zip(&whole))
        .map(|(&first, &whole)| (whole * paths - first * first_paths) / rest_paths)
        .collect();
    let lit: Vec<f32> = whole.iter().map(|block| block.dot(LUMA)).collect();
    let floor = floor(&lit)?;
    // A mean of n paths has a variance of v / n: the halves' difference v / a + v / b, the whole's
    // v / (a + b).
    let scale = (first_paths * rest_paths).sqrt() / paths;
    let differences = (first.iter().zip(&rest).zip(&lit))
        .map(|((&first, &rest), &lit)| (first - rest).dot(LUMA).abs() * scale / (lit + floor))
        .collect();
    Ok(percentiles(differences)(0.5))
}

/// Each block's error, as [`Scores`] says.
fn errors(ours: &[Vec3], theirs: &[Vec3], floor: f32) -> Vec<f32> {
    let pairs = ours.iter().zip(theirs);
    let error = |(ours, theirs): (&Vec3, &Vec3)| {
        (*ours - *theirs).dot(LUMA).abs() / (theirs.dot(LUMA) + floor)
    };
    pairs.map(error).collect()
}

/// [`FLOOR`] of the mean of `lit`, or why it's no measure: there's no light.
pub(crate) fn floor(lit: &[f32]) -> Result<f32, String> {
    let mean = lit.iter().map(|&of| f64::from(of)).sum::<f64>() / lit.len().max(1) as f64;
    if mean <= 0.0 {
        return Err("no light was traced".to_owned());
    }
    Ok(mean as f32 * FLOOR)
}

/// What gives the value a share of `values` is at or below, by the nearest rank; 0 for none.
pub(crate) fn percentiles(mut values: Vec<f32>) -> impl Fn(f32) -> f32 {
    values.sort_by(f32::total_cmp);
    move |share| {
        let last = values.len().saturating_sub(1);
        let rank = (share * last as f32).round() as usize;
        values.get(rank).copied().unwrap_or_default()
    }
}

/// The mean light of each block of `a` and of `b` that isn't black in both, row by row, or that
/// their sizes differ. The last column's and row's blocks may be narrower.
fn blocks_of(a: &Image, b: &Image) -> Result<(Vec<Vec3>, Vec<Vec3>), String> {
    if a.size != b.size || a.size.contains(&0) {
        return Err(format!("{:?} pixels aren't {:?}", a.size, b.size));
    }
    let both = blocks(a).into_iter().zip(blocks(b));
    Ok(both
        .filter(|&(a, b)| a != Vec3::ZERO || b != Vec3::ZERO)
        .unzip())
}

/// The mean light of each of `image`'s blocks, row by row.
pub(crate) fn blocks(image: &Image) -> Vec<Vec3> {
    blocks_by(image, |light| light)
}

/// The mean over each of `image`'s blocks of what `of` makes of its pixels, row by row.
pub(crate) fn blocks_by(image: &Image, of: impl Fn(Vec3) -> Vec3) -> Vec<Vec3> {
    let [width, height] = image.size.map(|side| side as usize);
    let across = width.div_ceil(BLOCK);
    let mut sums = vec![(Vec3::ZERO, 0.0_f32); across * height.div_ceil(BLOCK)];
    for (y, row) in image.pixels.chunks(width).enumerate() {
        for (x, &pixel) in row.iter().enumerate() {
            let (sum, count) = &mut sums[y / BLOCK * across + x / BLOCK];
            // Light below 0 stays: a part of traced light that's a difference of two has noise on
            // both sides of 0, which a block averages out.
            let pixel = pixel.map(|of| if of.is_finite() { of } else { 0.0 });
            *sum += of(Vec3::from_array(pixel));
            *count += 1.0;
        }
    }
    sums.into_iter().map(|(sum, count)| sum / count).collect()
}

/// `light` with what no eye sees as black: below 0, infinite or not a number.
pub(crate) fn finite(light: [f32; 3]) -> Vec3 {
    Vec3::from_array(light.map(|of| if of.is_finite() { of.max(0.0) } else { 0.0 }))
}

/// Linear sRGB `light`'s chromaticity, in CIE 1976 u'v'.
fn chromaticity(light: Vec3) -> Vec2 {
    let xyz = xyz(light);
    let sum = xyz.x + 15.0 * xyz.y + 3.0 * xyz.z;
    Vec2::new(4.0 * xyz.x, 9.0 * xyz.y) / sum.max(f32::MIN_POSITIVE)
}

/// Linear sRGB as CIE XYZ, by the matrix FLIP's reference code gives.
pub(crate) fn xyz(light: Vec3) -> Vec3 {
    Vec3::new(
        light.dot(Vec3::new(
            10_135_552.0 / 24_577_794.0,
            8_788_810.0 / 24_577_794.0,
            4_435_075.0 / 24_577_794.0,
        )),
        light.dot(Vec3::new(
            2_613_072.0 / 12_288_897.0,
            8_788_810.0 / 12_288_897.0,
            887_015.0 / 12_288_897.0,
        )),
        light.dot(Vec3::new(
            1_425_312.0 / 73_733_382.0,
            8_788_810.0 / 73_733_382.0,
            70_074_185.0 / 73_733_382.0,
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image of `size` blocks whose block at `x`, `y` is `light(x, y)`.
    fn image(size: [u32; 2], light: impl Fn(u32, u32) -> [f32; 3]) -> Image {
        let side = BLOCK as u32;
        let [width, height] = size.map(|blocks| blocks * side);
        let pixels = (0..width * height)
            .map(|at| light(at % width / side, at / width / side))
            .collect();
        Image {
            size: [width, height],
            pixels,
        }
    }

    fn near(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-4, "{a} isn't {b}");
    }

    #[test]
    fn the_same_light_scores_nothing_wrong() {
        let light = image([4, 3], |x, y| [x as f32, y as f32 + 0.5, 1.0]);
        let scores = score(&light, &light).expect("comparable");
        for error in [scores.typical, scores.p75, scores.p90, scores.color] {
            near(error, 0.0);
        }
        for ratio in [scores.light, scores.dark, scores.bright] {
            near(ratio, 1.0);
        }
    }

    /// Ten blocks of traced light 1, of which realtime has one to nine tenths too much: the
    /// percentiles are of those, over 1 and the floor.
    #[test]
    fn errors_are_shares_of_the_traced_light() {
        let traced = image([11, 1], |_, _| [1.0; 3]);
        let realtime = image([11, 1], |x, _| [1.0 + x as f32 * 0.1; 3]);
        let scores = score(&realtime, &traced).expect("comparable");
        near(scores.typical, 0.5 / 1.01);
        near(scores.p75, 0.8 / 1.01);
        near(scores.p90, 0.9 / 1.01);
        near(scores.light, 1.5);
        // White on white, however bright.
        near(scores.color, 0.0);
    }

    /// A part of a tenth of the view's light, half of it missing, is off by half of it, over it and
    /// 1% of the whole view's light.
    #[test]
    fn a_parts_errors_count_against_the_whole_view() {
        let [part, half, whole] = [0.1, 0.05, 1.0].map(|light| image([3, 1], |_, _| [light; 3]));
        let scores = score_part(&half, &part, &whole).expect("comparable");
        near(scores.typical, 0.05 / 0.11);
        near(scores.light, 0.5);
    }

    /// A view a quarter dim and a quarter bright, whose dim part realtime shows twice as light and
    /// whose bright part half.
    #[test]
    fn the_dark_and_the_bright_are_told_apart() {
        let traced = image([4, 1], |x, _| {
            [[0.1; 3], [1.0; 3], [1.0; 3], [8.0; 3]][x as usize]
        });
        let realtime = image([4, 1], |x, _| {
            [[0.2; 3], [1.0; 3], [1.0; 3], [4.0; 3]][x as usize]
        });
        let scores = score(&realtime, &traced).expect("comparable");
        near(scores.dark, 2.0);
        near(scores.bright, 0.5);
        near(scores.light, 6.2 / 10.1);
    }

    /// Red light of white's luminance errs only in color, by the distance from sRGB's red primary
    /// (u' 0.4507, v' 0.5229) to its white (0.1978, 0.4683).
    #[test]
    fn color_is_apart_from_light() {
        let white = image([2, 2], |_, _| [1.0; 3]);
        let red = image([2, 2], |_, _| [1.0 / LUMA.x, 0.0, 0.0]);
        let scores = score(&red, &white).expect("comparable");
        near(scores.typical, 0.0);
        assert!((scores.color - 0.2587).abs() < 1e-3, "{}", scores.color);
    }

    /// What neither shows, such as a room's outside, leaves the scores as they are.
    #[test]
    fn blocks_black_in_both_do_not_count() {
        let within = |light: f32| move |x: u32, _: u32| [if x < 4 { light } else { 0.0 }; 3];
        let [few, many] = [4, 40].map(|across| {
            let [realtime, traced] = [1.5, 1.0].map(|light| image([across, 1], within(light)));
            score(&realtime, &traced).expect("comparable")
        });
        assert_eq!(few, many);
        near(few.typical, 0.5 / 1.01);
    }

    #[test]
    fn broken_pixels_are_black_and_unlike_images_refused() {
        let traced = image([2, 1], |_, _| [1.0; 3]);
        let mut realtime = traced.clone();
        realtime.pixels[0] = [f32::NAN, f32::INFINITY, 0.0];
        let scores = score(&realtime, &traced).expect("comparable");
        near(scores.light, 127.0 / 128.0);
        assert!(score(&traced, &image([1, 2], |_, _| [1.0; 3])).is_err());
        assert!(score(&traced, &image([2, 1], |_, _| [0.0; 3])).is_err());
    }

    /// Noise's score is what the whole's noise alone scores against light without any: from
    /// `paths` random paths a pixel, some of them its first half.
    #[test]
    fn noise_is_what_noise_alone_would_score() {
        let mut state = 1_u32;
        let mut random = || {
            state = gg_core::math::lowbias32(state.wrapping_add(0x9e37_79b9));
            state as f32 / u32::MAX as f32
        };
        let (paths, first) = (24, 8);
        let clean = image([40, 40], |_, _| [0.5; 3]);
        let (mut whole, mut half) = (clean.clone(), clean.clone());
        for (whole, half) in whole.pixels.iter_mut().zip(&mut half.pixels) {
            let mut sum = 0.0;
            for path in 1..=paths {
                sum += random();
                if path == first {
                    *half = [sum / first as f32; 3];
                }
            }
            *whole = [sum / paths as f32; 3];
        }
        let alone = score(&whole, &clean).expect("comparable").typical;
        let told = noise(&whole, paths, &half, first).expect("comparable");
        assert!((told / alone - 1.0).abs() < 0.1, "{told} isn't {alone}");
        near(noise(&clean, 2, &clean, 1).expect("comparable"), 0.0);
        assert!(noise(&whole, 8, &half, 8).is_err());
    }
}
