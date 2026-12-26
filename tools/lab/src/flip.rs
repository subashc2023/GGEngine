//! LDR-FLIP: the difference a person sees flipping between two pictures of the same view, a pixel
//! at a time, from 0 for none to 1.
//!
//! After Andersson, Nilsson, Akenine-Möller, Oskarsson, Åström and Fairchild, "FLIP: A Difference
//! Evaluator for Alternating Images", 2020, with its reference code's constants:
//!
//! - Colors, as opponent channels (YCxCz), blurred by how finely the eye resolves each at the
//!   viewing distance, then compared in Hunt-adjusted CIELAB by the HyAB distance.
//! - Features: edges and points in the pictures' lightness, unblurred, compared by magnitude.
//! - A pixel's difference is its color's, raised to a power that shrinks with its features'.
//!
//! The pictures are linear light from 0 to 1, as a display gives it. Past their edges, they go on
//! as their edges' pixels.

use std::f32::consts::PI;

use gg_core::math::{Vec2, Vec3, libm};

use crate::each_row;
use crate::score::xyz;
use crate::{Image, Surfaces};

/// The pixels a degree of sight covers: a display 0.7 m wide of 3,840 pixels, from 0.7 m.
pub const PIXELS_PER_DEGREE: f32 = 67.020_64;

/// The largest color difference's exponent, and where the compression of the largest starts, as a
/// share of the most and as what it maps to.
const COLOR_POWER: f32 = 0.7;
const COLOR_KNEE: f32 = 0.4;
const COLOR_AT_KNEE: f32 = 0.95;

/// The width of the eye's edge and point detectors, in degrees, and their differences' exponent.
const FEATURE_WIDTH: f32 = 0.082;
const FEATURE_POWER: f32 = 0.5;

/// The contrast sensitivity of each opponent channel, lightness, red-green and blue-yellow: two
/// Gaussians, each a height and a spread in degrees squared.
const SENSITIVITIES: [[[f32; 2]; 2]; 3] = [
    [[1.0, 0.0047], [0.0, 1e-5]],
    [[1.0, 0.0053], [0.0, 1e-5]],
    [[34.1, 0.04], [13.5, 0.025]],
];

/// The mean of [`map`] over the pixels that show `surfaces`.
///
/// Fails as it does, and if none does.
pub fn mean(reference: &Image, test: &Image, surfaces: &Surfaces) -> Result<f32, String> {
    let map = map(reference, test)?;
    surfaces.fits(test.size)?;
    let drawn = (map.iter().enumerate()).filter(|&(at, _)| surfaces.draws(at));
    let (sum, count) = drawn.fold((0.0, 0_usize), |(sum, count), (_, &of)| {
        (sum + f64::from(of), count + 1)
    });
    match count {
        0 => Err("nothing is drawn".to_owned()),
        _ => Ok((sum / count as f64) as f32),
    }
}

/// Each pixel's FLIP between `reference` and `test`, top row first, or that their sizes differ.
pub fn map(reference: &Image, test: &Image) -> Result<Vec<f32>, String> {
    if reference.size != test.size || test.size.contains(&0) {
        return Err(format!(
            "{:?} pixels aren't {:?}",
            test.size, reference.size
        ));
    }
    let width = test.size[0] as usize;
    let [reference, test] = [reference, test].map(|image| Seen::of(image, width));
    // Two of the display's colors are at most this far apart: its green and its blue.
    let most = hyab(hunt_lab(Vec3::Y), hunt_lab(Vec3::Z));
    let most = libm::powf(most, COLOR_POWER);
    let knee = COLOR_KNEE * most;
    let mut map = vec![0.0; test.colors.len()];
    each_row(&mut map, width, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            let at = y * width + x;
            let apart = hyab(reference.colors[at], test.colors[at]);
            let apart = libm::powf(apart, COLOR_POWER);
            let color = if apart < knee {
                COLOR_AT_KNEE / knee * apart
            } else {
                COLOR_AT_KNEE + (apart - knee) / (most - knee) * (1.0 - COLOR_AT_KNEE)
            };
            // An edge's and a point's magnitudes.
            let features = (reference.features[at] - test.features[at]).abs();
            let feature = std::f32::consts::FRAC_1_SQRT_2 * features.max_element();
            let feature = libm::powf(feature, FEATURE_POWER).min(1.0);
            *out = libm::powf(color.min(1.0), 1.0 - feature);
        }
    });
    Ok(map)
}

/// A picture as the eye takes it.
struct Seen {
    /// Each pixel's blurred color, in Hunt-adjusted CIELAB.
    colors: Vec<Vec3>,
    /// The magnitudes of each pixel's edge and point.
    features: Vec<Vec2>,
}

impl Seen {
    fn of(image: &Image, width: usize) -> Self {
        let mut opponent = vec![Vec3::ZERO; image.pixels.len()];
        each_row(&mut opponent, width, |y, row| {
            for (out, &pixel) in row.iter_mut().zip(&image.pixels[y * width..]) {
                let light = crate::score::finite(pixel).min(Vec3::ONE);
                *out = opponent_of(light);
            }
        });
        let mut colors = blurred(&opponent, width);
        each_row(&mut colors, width, |_, row| {
            for color in row {
                let light = light_of(*color).clamp(Vec3::ZERO, Vec3::ONE);
                *color = hunt_lab(light);
            }
        });
        Self {
            colors,
            features: features(&opponent, width),
        }
    }
}

/// `opponent`'s channels, each blurred by the eye's sensitivity to it.
fn blurred(opponent: &[Vec3], width: usize) -> Vec<Vec3> {
    // Three times the widest Gaussian's deviation.
    let widest = (SENSITIVITIES.iter().flatten()).fold(0.0_f32, |most, &[_, b]| most.max(b));
    let radius = (3.0 * (widest / (2.0 * PI * PI)).sqrt() * PIXELS_PER_DEGREE).ceil() as i32;
    // A Gaussian in two dimensions is the product of one along each, so each of the two is a pass
    // across and one down, weighed by its height.
    let gaussian = |term: usize| -> Vec<Vec3> {
        let weight = |x: i32, channel: usize| {
            let [_, b] = SENSITIVITIES[channel][term];
            let degrees = x as f32 / PIXELS_PER_DEGREE;
            libm::expf(-PI * PI * degrees * degrees / b)
        };
        let channels = |x| Vec3::from_array([0, 1, 2].map(|channel| weight(x, channel)));
        (-radius..=radius).map(channels).collect()
    };
    let heights = [0, 1].map(|term| {
        Vec3::from_array([0, 1, 2].map(|channel: usize| {
            let [a, b] = SENSITIVITIES[channel][term];
            a * (PI / b).sqrt()
        }))
    });
    let kernels = [gaussian(0), gaussian(1)];
    let totals = [0, 1].map(|term: usize| {
        let sum: Vec3 = kernels[term].iter().sum();
        heights[term] * sum * sum
    });
    let whole = totals[0] + totals[1];
    let [first, second] = [0, 1].map(|term: usize| {
        let across = convolved(opponent, width, &kernels[term], Along::Row);
        convolved(&across, width, &kernels[term], Along::Column)
    });
    let mixed = first.into_iter().zip(second);
    mixed
        .map(|(first, second)| (first * heights[0] + second * heights[1]) / whole)
        .collect()
}

/// The magnitudes of the edge and the point at each pixel of `opponent`'s lightness.
fn features(opponent: &[Vec3], width: usize) -> Vec<Vec2> {
    let deviation = 0.5 * FEATURE_WIDTH * PIXELS_PER_DEGREE;
    let radius = (3.0 * deviation).ceil() as i32;
    let bell = |x: i32| libm::expf(-(x * x) as f32 / (2.0 * deviation * deviation));
    let round: f32 = (-radius..=radius).map(bell).sum();
    // The Gaussian's first derivative finds edges and its second points. The parts of each above
    // and below 0 are scaled to sum to 1 and -1.
    let scaled = |weight: &dyn Fn(i32) -> f32| -> Vec<f32> {
        let weights: Vec<f32> = (-radius..=radius).map(weight).collect();
        let above: f32 = weights.iter().filter(|&&of| of > 0.0).sum();
        let below: f32 = -weights.iter().filter(|&&of| of < 0.0).sum::<f32>();
        let scale = |of: f32| if of < 0.0 { of / below } else { of / above };
        weights.into_iter().map(scale).collect()
    };
    let edge = scaled(&|x| -x as f32 * bell(x));
    let point = scaled(&|x| ((x * x) as f32 / (deviation * deviation) - 1.0) * bell(x));
    let derived: Vec<Vec2> = edge.into_iter().zip(point).map(Vec2::from).collect();
    let smooth: Vec<Vec2> = (-radius..=radius)
        .map(|x| Vec2::splat(bell(x) / round))
        .collect();
    let lightness: Vec<Vec2> = (opponent.iter())
        .map(|color| Vec2::splat((color.x + 16.0) / 116.0))
        .collect();
    // Along one axis the derivative, along the other the smoothing.
    let along = |first: &[Vec2], second: &[Vec2]| {
        let across = convolved(&lightness, width, first, Along::Row);
        convolved(&across, width, second, Along::Column)
    };
    let (across, down) = (along(&derived, &smooth), along(&smooth, &derived));
    let pairs = across.into_iter().zip(down);
    pairs
        .map(|(x, y)| Vec2::new(Vec2::new(x.x, y.x).length(), Vec2::new(x.y, y.y).length()))
        .collect()
}

/// Which way a pass over a picture weighs its neighbors.
#[derive(Clone, Copy)]
enum Along {
    Row,
    Column,
}

/// `pixels`, rows of `width`, each the sum of its neighbors along one axis times `kernel`, whose
/// middle is the pixel's own. Past the edges are the edges' pixels.
fn convolved<T>(pixels: &[T], width: usize, kernel: &[T], along: Along) -> Vec<T>
where
    T: Copy + Default + Send + Sync + std::ops::Mul<Output = T> + std::ops::AddAssign,
{
    let radius = kernel.len() / 2;
    let height = pixels.len() / width;
    let mut out = vec![T::default(); pixels.len()];
    each_row(&mut out, width, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            let mut sum = T::default();
            for (offset, &weight) in kernel.iter().enumerate() {
                let near =
                    |at: usize, side: usize| (at + offset).saturating_sub(radius).min(side - 1);
                let at = match along {
                    Along::Row => y * width + near(x, width),
                    Along::Column => near(y, height) * width + x,
                };
                sum += pixels[at] * weight;
            }
            *out = sum;
        }
    });
    out
}

/// The display's white, linear sRGB's 1, 1, 1, in XYZ.
fn white() -> Vec3 {
    xyz(Vec3::ONE)
}

/// Linear sRGB as YCxCz: CIELAB's opponents without its cube roots, so that blurring them blurs
/// light.
fn opponent_of(light: Vec3) -> Vec3 {
    let of = xyz(light) / white();
    Vec3::new(
        116.0 * of.y - 16.0,
        500.0 * (of.x - of.y),
        200.0 * (of.y - of.z),
    )
}

/// YCxCz as linear sRGB.
fn light_of(opponent: Vec3) -> Vec3 {
    let y = (opponent.x + 16.0) / 116.0;
    let xyz = Vec3::new(y + opponent.y / 500.0, y, y - opponent.z / 200.0) * white();
    // The inverse of `xyz`'s matrix.
    Vec3::new(
        xyz.dot(Vec3::new(3.241_003_2, -1.537_399, -0.498_615_9)),
        xyz.dot(Vec3::new(-0.969_224_3, 1.875_93, 0.041_554_23)),
        xyz.dot(Vec3::new(0.055_639_42, -0.204_011_2, 1.057_149)),
    )
}

/// Linear sRGB as CIELAB, its colors fading with its lightness, as Hunt found the eye's do.
fn hunt_lab(light: Vec3) -> Vec3 {
    let of = xyz(light) / white();
    let root = |of: f32| {
        const KNEE: f32 = 6.0 / 29.0;
        if of > KNEE * KNEE * KNEE {
            libm::cbrtf(of)
        } else {
            of / (3.0 * KNEE * KNEE) + 4.0 / 29.0
        }
    };
    let [x, y, z] = of.to_array().map(root);
    let lightness = 116.0 * y - 16.0;
    let fade = 0.01 * lightness;
    Vec3::new(lightness, 500.0 * (x - y) * fade, 200.0 * (y - z) * fade)
}

/// Two colors' HyAB distance: their lightnesses' and, apart from it, their hues' and chromas'.
fn hyab(a: Vec3, b: Vec3) -> f32 {
    let by = a - b;
    by.x.abs() + Vec2::new(by.y, by.z).length()
}

/// [`PIXELS_PER_DEGREE`] is what its display and distance make it.
const _: () = {
    let made = 0.7 * (3840.0 / 0.7) * (PI / 180.0);
    assert!((made - PIXELS_PER_DEGREE).abs() < 1e-3);
};

#[cfg(test)]
mod tests {
    use super::*;

    /// The mean over all of two pictures.
    fn mean(reference: &Image, test: &Image) -> Result<f32, String> {
        let white = Image {
            size: reference.size,
            pixels: vec![[1.0; 3]; reference.pixels.len()],
        };
        let all = Surfaces::of(&white, &white, &white)?;
        super::mean(reference, test, &all)
    }

    fn image(size: [u32; 2], light: impl Fn(u32, u32) -> [f32; 3]) -> Image {
        let [width, height] = size;
        let pixels = (0..width * height).map(|at| light(at % width, at / width));
        Image {
            size,
            pixels: pixels.collect(),
        }
    }

    fn near(a: f32, b: f32, within: f32) {
        assert!((a - b).abs() < within, "{a} isn't {b}");
    }

    /// A checkerboard of `side` pixels, `a` and `b`.
    fn checks(side: u32, a: [f32; 3], b: [f32; 3]) -> Image {
        image([64, 64], |x, y| {
            if (x / side + y / side).is_multiple_of(2) {
                a
            } else {
                b
            }
        })
    }

    #[test]
    fn the_same_picture_differs_nowhere() {
        let picture = checks(5, [0.9, 0.2, 0.1], [0.0, 0.3, 0.8]);
        assert!(
            map(&picture, &picture)
                .expect("comparable")
                .iter()
                .all(|&of| of == 0.0)
        );
        assert!(mean(&picture, &image([1, 1], |_, _| [0.0; 3])).is_err());
    }

    /// Flat pictures have no features, so their difference is their colors' alone:
    ///
    /// - The display's green and blue are the farthest apart, at 1.
    /// - Black and white, 100 apart in lightness: 100^0.7 is 25.12 of the most's 41.28, past the
    ///   knee at 16.51, so 0.95 + 0.05 (25.12 - 16.51) / (41.28 - 16.51), as the paper's mapping
    ///   gives.
    #[test]
    fn flat_colors_differ_as_the_paper_maps_them() {
        let flat = |light| image([32, 32], |_, _| light);
        let between = |a, b| mean(&flat(a), &flat(b)).expect("comparable");
        near(between([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]), 1.0, 1e-3);
        near(between([0.0; 3], [1.0; 3]), 0.9674, 1e-3);
        // Either way round, and more for more.
        let (little, more) = (between([0.5; 3], [0.52; 3]), between([0.5; 3], [0.7; 3]));
        assert!(
            0.0 < little && little < more && more < 0.5,
            "{little} {more}"
        );
        near(between([0.7; 3], [0.5; 3]), more, 1e-6);
    }

    /// Checks of a pixel blur to gray at this distance, so against gray they differ less than
    /// checks an eye resolves, and an edge moved differs only near where it was.
    #[test]
    fn what_the_eye_resolves_differs_more() {
        let gray = image([64, 64], |_, _| [0.5; 3]);
        let against = |side| mean(&gray, &checks(side, [0.0; 3], [1.0; 3])).expect("comparable");
        assert!(
            against(1) < 0.5 * against(16),
            "{} {}",
            against(1),
            against(16)
        );

        let edge = |at: u32| image([64, 64], move |x, _| [if x < at { 0.1 } else { 0.8 }; 3]);
        let moved = map(&edge(32), &edge(34)).expect("comparable");
        let row = &moved[64 * 32..64 * 33];
        assert!(row[33] > 0.3, "{}", row[33]);
        assert!(row[2] < 1e-3 && row[62] < 1e-3, "{} {}", row[2], row[62]);
    }

    /// The opponent channels come back as the light they were made of.
    #[test]
    fn opponents_undo() {
        for light in [Vec3::ZERO, Vec3::ONE, Vec3::X, Vec3::new(0.2, 0.7, 0.05)] {
            let back = light_of(opponent_of(light));
            assert!(back.distance(light) < 1e-3, "{back} isn't {light}");
        }
    }
}
