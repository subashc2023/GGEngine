//! A view's scores: realtime light against traced light, in linear light, over blocks of 8 by 8
//! pixels.
//!
//! Blocks average out what a pixel's edge, texture and noise add, so the scores are of light, not
//! of sharpness. A pixel that isn't finite counts as black. Only blocks that show a
//! [surface](Surfaces) count: a sky is one image in both renderers, so it would score a view well
//! by how much of it shows.

use gg_core::math::{Vec2, Vec3, libm};

use crate::{Image, Surfaces};

/// A block's side, in pixels.
pub const BLOCK: usize = 8;

/// What's added to both lights of a block before their ratio: this share of the mean traced light
/// of the blocks that show a surface. So a block in the dark doesn't count for more than an eye
/// would make of it.
const FLOOR: f32 = 0.01;

/// Linear sRGB's luminance, as the shaders' `LUMA`.
pub(crate) const LUMA: Vec3 = Vec3::new(0.2126, 0.7152, 0.0722);

/// How far a view's realtime light is from its traced light.
///
/// A block's error is `|ln((realtime + floor) / (traced + floor))|` over luminance, the floor 1% of
/// the mean traced light of the blocks that show a surface. So it's about the share a block is off
/// by, and the same for twice the light as for half of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scores {
    /// Realtime's total light over the traced total: 1 where they agree.
    pub light: f32,
    /// The mean of the blocks' errors.
    pub mean: f32,
    /// The median block's.
    pub typical: f32,
    /// The error that nine tenths of the blocks are within.
    pub p90: f32,
    /// The shares of the blocks whose error is over 0.1 and over 0.25.
    pub past10: f32,
    pub past25: f32,
    /// The total ratios, as `light`, over the quarter of the blocks with the least traced light,
    /// and the quarter with the most.
    pub dark: f32,
    pub bright: f32,
    /// The distance between a block's chromaticities, in CIE 1976 u'v', that nine tenths of the
    /// blocks are within. 0.004 is about what an eye tells apart. Blocks darker than 1% of the
    /// mean, of either, don't count.
    pub color: f32,
}

/// `realtime`'s scores against `traced` over what shows `surfaces`, or why they can't be compared:
/// their sizes differ, or no light was traced there.
pub fn score(realtime: &Image, traced: &Image, surfaces: &Surfaces) -> Result<Scores, String> {
    score_part(realtime, traced, traced, surfaces)
}

/// [`score`] of a part of a view's light, `whole` being all of its traced light, whose mean the
/// part's errors count against: a part that's next to nothing isn't far off.
///
/// Fails as `score` does.
pub fn score_part(
    realtime: &Image,
    traced: &Image,
    whole: &Image,
    surfaces: &Surfaces,
) -> Result<Scores, String> {
    let [ours, theirs, whole] = drawn([realtime, traced, whole], surfaces)?;
    floor(theirs.iter().map(|block| block.dot(LUMA)))?;
    let floor = floor(whole.iter().map(|block| block.dot(LUMA)))?;
    Ok(scores(&ours, &theirs, floor))
}

/// The scores of what each of `things` covers, by its blocks counted row by row, against the whole
/// view's mean.
///
/// Fails as [`score`] does.
///
/// # Panics
///
/// - A thing covers no block, or one that the view doesn't have.
pub fn score_things(
    realtime: &Image,
    traced: &Image,
    surfaces: &Surfaces,
    things: &[Vec<usize>],
) -> Result<Vec<Scores>, String> {
    let [whole] = drawn([traced], surfaces)?;
    let floor = floor(whole.iter().map(|block| block.dot(LUMA)))?;
    surfaces.fits(realtime.size)?;
    let [ours, theirs] = [realtime, traced].map(blocks);
    let scored = things.iter().map(|covered| {
        let [ours, theirs] = [&ours, &theirs]
            .map(|blocks| -> Vec<Vec3> { covered.iter().map(|&at| blocks[at]).collect() });
        scores(&ours, &theirs, floor)
    });
    Ok(scored.collect())
}

/// The scores of blocks of realtime light, `ours`, against the same of traced light, `theirs`: at
/// least one.
fn scores(ours: &[Vec3], theirs: &[Vec3], floor: f32) -> Scores {
    let lit: Vec<f32> = theirs.iter().map(|block| block.dot(LUMA)).collect();
    let errors: Vec<f32> = (ours.iter().zip(&lit))
        .map(|(ours, &lit)| log_error(ours.dot(LUMA), lit, floor).abs())
        .collect();
    let blocks = errors.len() as f32;
    let past = |error: f32| errors.iter().filter(|&&of| of > error).count() as f32 / blocks;
    let (past10, past25) = (past(0.1), past(0.25));
    let mean = errors.iter().sum::<f32>() / blocks;

    let mut darkest: Vec<usize> = (0..lit.len()).collect();
    darkest.sort_by(|&a, &b| lit[a].total_cmp(&lit[b]));
    let ratio = |blocks: &[usize]| {
        let total =
            |of: &[Vec3]| -> f64 { blocks.iter().map(|&at| f64::from(of[at].dot(LUMA))).sum() };
        // A quarter without traced light has no ratio: 1 is no error, which `mean` counts.
        match total(theirs) {
            traced if traced > 0.0 => (total(ours) / traced) as f32,
            _ => 1.0,
        }
    };
    let quarter = lit.len().div_ceil(4);

    let colors = ours.iter().zip(theirs).filter(|(ours, theirs)| {
        // Chromaticity has no meaning without light.
        ours.dot(LUMA) >= floor && theirs.dot(LUMA) >= floor
    });
    let colors = colors.map(|(&ours, &theirs)| chromaticity(ours).distance(chromaticity(theirs)));
    let within = percentiles(errors);
    Scores {
        light: ratio(&darkest),
        mean,
        typical: within(0.5),
        p90: within(0.9),
        past10,
        past25,
        dark: ratio(&darkest[..quarter]),
        bright: ratio(&darkest[lit.len() - quarter..]),
        color: percentiles(colors.collect())(0.9),
    }
}

/// The error that noise alone would score as `mean` against `whole`, light traced by `paths` paths
/// a pixel, given `half`, the mean of its first `half_paths`.
///
/// The paths after the first half are independent of them, so the two halves' difference shows
/// each half's noise. It's scaled to what the whole's own noise would be.
///
/// Fails as [`score`] does, and where `half_paths` isn't between 0 and `paths`.
pub fn noise(
    whole: &Image,
    paths: u32,
    half: &Image,
    half_paths: u32,
    surfaces: &Surfaces,
) -> Result<f32, String> {
    if half_paths == 0 || half_paths >= paths {
        return Err(format!("{half_paths} paths aren't a part of {paths}"));
    }
    let [first, whole] = drawn([half, whole], surfaces)?;
    let [paths, first_paths] = [paths, half_paths].map(|paths| paths as f32);
    let rest_paths = paths - first_paths;
    let rest: Vec<Vec3> = (first.iter().zip(&whole))
        .map(|(&first, &whole)| (whole * paths - first * first_paths) / rest_paths)
        .collect();
    let lit: Vec<f32> = whole.iter().map(|block| block.dot(LUMA)).collect();
    let floor = floor(lit.iter().copied())?;
    // A mean of n paths has a variance of v / n: the halves' difference v / a + v / b, the whole's
    // v / (a + b).
    let scale = (first_paths * rest_paths).sqrt() / paths;
    let differences = (first.iter().zip(&rest).zip(&lit))
        .map(|((&first, &rest), &lit)| (first - rest).dot(LUMA).abs() * scale / (lit + floor));
    Ok(differences.sum::<f32>() / lit.len() as f32)
}

/// How far `traced` light is from Cycles' of the same view, as [`Scores::mean`]. `still` holds a pixel
/// for each block.
///
/// Both renderers of the engine read one importer's materials and shade by one `brdf`, so a fault there
/// shows in no score of one against the other, and here it does.
///
/// Fails as [`score`] does, and where `still` isn't of `traced`'s blocks.
pub fn cycles(traced: &Image, still: &Image, surfaces: &Surfaces) -> Result<f32, String> {
    if still.size != traced.size.map(|side| side.div_ceil(BLOCK as u32)) {
        return Err(format!(
            "a still of {:?} pixels isn't of a view of {:?} in blocks of {BLOCK}",
            still.size, traced.size
        ));
    }
    let [width, _] = traced.size.map(|side| side as usize);
    let across = still.size[0] as usize;
    let block = |at: usize| still.pixels[at / width / BLOCK * across + at % width / BLOCK];
    let still = Image {
        size: traced.size,
        pixels: (0..traced.pixels.len()).map(block).collect(),
    };
    Ok(score(traced, &still, surfaces)?.mean)
}

/// The natural log of `ours` over `theirs`, as [`Scores`] says: above 0 where ours is brighter.
pub(crate) fn log_error(ours: f32, theirs: f32, floor: f32) -> f32 {
    // A part of the light that's a difference of two may be a little below 0.
    libm::logf((ours.max(0.0) + floor) / (theirs.max(0.0) + floor))
}

/// [`FLOOR`] of the mean of `lit`, or why it's no measure: there's no light.
pub(crate) fn floor(lit: impl Iterator<Item = f32>) -> Result<f32, String> {
    let (sum, count) = lit.fold((0.0, 0_usize), |(sum, count), of| {
        (sum + f64::from(of), count + 1)
    });
    let mean = sum / count.max(1) as f64;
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

/// The mean light of each block of `images` that shows one of `surfaces`, row by row, or that a size
/// isn't the surfaces'. The last column's and row's blocks may be narrower.
fn drawn<const N: usize>(
    images: [&Image; N],
    surfaces: &Surfaces,
) -> Result<[Vec<Vec3>; N], String> {
    for image in images {
        surfaces.fits(image.size)?;
    }
    Ok(images.map(|image| {
        let drawn = blocks(image).into_iter().zip(surfaces.drawn());
        drawn
            .filter_map(|(block, drawn)| drawn.then_some(block))
            .collect()
    }))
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

    /// A still holds a pixel a block, and one of another size is refused.
    #[test]
    fn a_still_is_held_to_the_blocks_it_stands_for() {
        let traced = image([4, 3], |x, y| [1.0 + (x + 4 * y) as f32; 3]);
        let still = |size: [u32; 2], brighter: f32| Image {
            size,
            pixels: (0..size[0] * size[1])
                .map(|at| [(1.0 + at as f32) * brighter; 3])
                .collect(),
        };
        let off = |still: &Image| cycles(&traced, still, &everywhere(&traced));
        assert_eq!(off(&still([4, 3], 1.0)), Ok(0.0));
        let darker = off(&still([4, 3], 0.8)).expect("one view");
        // Less than ln 1.25 by the floor under both.
        assert!((0.215..0.2232).contains(&darker), "{darker}");
        assert!(off(&still([3, 4], 1.0)).is_err());
    }

    /// `realtime`'s scores where every block shows something.
    fn scored(realtime: &Image, traced: &Image) -> Result<Scores, String> {
        score(realtime, traced, &everywhere(traced))
    }

    /// Something drawn over all of a view of `image`'s size.
    fn everywhere(image: &Image) -> Surfaces {
        let white = Image {
            size: image.size,
            pixels: vec![[1.0; 3]; image.pixels.len()],
        };
        Surfaces::of(&white, &white, &white).expect("one size")
    }

    fn near(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-4, "{a} isn't {b}");
    }

    #[test]
    fn the_same_light_scores_nothing_wrong() {
        let light = image([4, 3], |x, y| [x as f32, y as f32 + 0.5, 1.0]);
        let scores = scored(&light, &light).expect("comparable");
        for error in [scores.mean, scores.p90, scores.past10, scores.color] {
            near(error, 0.0);
        }
        for ratio in [scores.light, scores.dark, scores.bright] {
            near(ratio, 1.0);
        }
    }

    /// Eleven blocks of traced light 1, of which realtime has none to ten tenths too much: the
    /// errors are the logs of those, over 1 and the floor, and as large for as much too little.
    #[test]
    fn errors_are_logs_of_the_ratio() {
        let traced = image([11, 1], |_, _| [1.0; 3]);
        let realtime = image([11, 1], |x, _| [1.0 + x as f32 * 0.1; 3]);
        let scores = scored(&realtime, &traced).expect("comparable");
        let log = |light: f32| libm::logf((light + 0.01) / 1.01);
        near(scores.typical, log(1.5));
        near(scores.p90, log(1.9));
        let sum: f32 = (0..11_u8).map(|x| log(1.0 + f32::from(x) * 0.1)).sum();
        near(scores.mean, sum / 11.0);
        // Those of 1.2 on, and of 1.3 on: 1.1 with the floor is within a tenth.
        near(scores.past10, 9.0 / 11.0);
        near(scores.past25, 8.0 / 11.0);
        near(scores.light, 1.5);
        let halved = image([1, 1], |_, _| [0.5 - 0.005; 3]);
        let scores = scored(&halved, &image([1, 1], |_, _| [1.0; 3])).expect("comparable");
        near(scores.mean, std::f32::consts::LN_2);
        // White on white, however bright.
        near(scores.color, 0.0);
    }

    /// A part of a tenth of the view's light, half of it missing, is off by the log of half of it,
    /// with 1% of the whole view's light in both.
    #[test]
    fn a_parts_errors_count_against_the_whole_view() {
        let [part, half, whole] = [0.1, 0.05, 1.0].map(|light| image([3, 1], |_, _| [light; 3]));
        let scores = score_part(&half, &part, &whole, &everywhere(&part)).expect("comparable");
        near(scores.typical, libm::logf(0.11 / 0.06));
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
        let scores = scored(&realtime, &traced).expect("comparable");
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
        let scores = scored(&red, &white).expect("comparable");
        near(scores.typical, 0.0);
        assert!((scores.color - 0.2587).abs() < 1e-3, "{}", scores.color);
    }

    /// A sky, which both renderers take from one image, leaves the scores as they are however much
    /// of it shows.
    #[test]
    fn only_surfaces_count() {
        let within = |light: f32| move |x: u32, _: u32| [if x < 4 { light } else { 9.0 }; 3];
        let [few, many] = [5, 40].map(|across| {
            let [realtime, traced] = [1.5, 1.0].map(|light| image([across, 1], within(light)));
            let drawn = image([across, 1], |x, _| [if x < 4 { 1.0 } else { 0.0 }; 3]);
            let surfaces = Surfaces::of(&drawn, &drawn, &drawn).expect("one size");
            score(&realtime, &traced, &surfaces).expect("comparable")
        });
        assert_eq!(few, many);
        near(few.typical, libm::logf(1.51 / 1.01));
    }

    #[test]
    fn broken_pixels_are_black_and_unlike_images_refused() {
        let traced = image([2, 1], |_, _| [1.0; 3]);
        let mut realtime = traced.clone();
        realtime.pixels[0] = [f32::NAN, f32::INFINITY, 0.0];
        let scores = scored(&realtime, &traced).expect("comparable");
        near(scores.light, 127.0 / 128.0);
        assert!(scored(&traced, &image([1, 2], |_, _| [1.0; 3])).is_err());
        assert!(scored(&traced, &image([2, 1], |_, _| [0.0; 3])).is_err());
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
        let alone = scored(&whole, &clean).expect("comparable").mean;
        let all = everywhere(&clean);
        let told = noise(&whole, paths, &half, first, &all).expect("comparable");
        assert!((told / alone - 1.0).abs() < 0.1, "{told} isn't {alone}");
        near(noise(&clean, 2, &clean, 1, &all).expect("comparable"), 0.0);
        assert!(noise(&whole, 8, &half, 8, &all).is_err());
    }
}
