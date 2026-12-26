//! Whether light that paths found is whole, and whether light kept is still what paths would find.
//!
//! Both rest on the tracer's own promise: a pixel's paths are seeded by their numbers and summed in
//! order. So the same paths through the same scene give the same image, and the paths after them only
//! add light.

use crate::Image;

/// The pixels of `traced` that can't be light, by their places counted row by row: at the most a half
/// float holds, and over 100 times as bright as each pixel round it.
///
/// Light that bright, such as the sun's disk, spreads to the pixels round it by antialiasing. A value
/// a GPU lost, which paths add to their mean for good, stands alone.
pub fn stray(traced: &Image) -> Vec<usize> {
    const MOST: f32 = 65_504.0;
    let [width, height] = traced.size.map(|side| side as usize);
    let brightest = |at: usize| traced.pixels[at].into_iter().fold(0.0, f32::max);
    let alone = |at: usize| {
        let [x, y] = [at % width, at / width];
        let mut round = (y.saturating_sub(1)..=(y + 1).min(height - 1))
            .flat_map(|y| (x.saturating_sub(1)..=(x + 1).min(width - 1)).map(move |x| [x, y]))
            .filter(|&near| near != [x, y]);
        round.all(|[x, y]| brightest(y * width + x) < MOST / 100.0)
    };
    (0..traced.pixels.len())
        .filter(|&at| brightest(at) >= MOST && alone(at))
        .collect()
}

/// The pixels where paths lost light they had found, as [`stray`] counts them: a channel holds less in
/// all by its `paths` paths, whose mean `whole` is, than by the `first_paths` of them whose mean
/// `first` is.
///
/// Light only adds, so a GPU dropped the sum on the way. Two means rounded to half floats are off by
/// up to 0.1% together, so less than 0.2% isn't told. Nor is a sum that `whole` would show as under
/// 0.0001, which halves hold coarsely.
///
/// # Panics
///
/// - The images' sizes differ.
pub fn lost(first: &Image, first_paths: u32, whole: &Image, paths: u32) -> Vec<usize> {
    assert_eq!(first.size, whole.size, "one view's light");
    let share = f64::from(first_paths) / f64::from(paths) * 0.998;
    let fell = |(first, whole): (&[f32; 3], &[f32; 3])| {
        (first.iter().zip(whole)).any(|(&first, &whole)| {
            let least = f64::from(first) * share;
            least > 1e-4 && f64::from(whole) < least
        })
    };
    let pairs = first.pixels.iter().zip(&whole.pixels).enumerate();
    pairs
        .filter_map(|(at, pair)| fell(pair).then_some(at))
        .collect()
}

/// Whether two means of the same few paths a pixel, `kept` and `now`, are of the same light.
///
/// A path that finds other light changes its pixel, and paths of any pixel may meet any change. So
/// the images are of the same light where no more than a pixel in 10,000 differs, by over 0.2% in a
/// channel, and the view's light doesn't by over 0.1%.
///
/// The rest is no change: half floats round by up to 0.05%, a compiler that orders the same sums
/// otherwise may send a path near an edge past it, and a GPU may lose a value. Two builds on an M5 Max
/// whose tracers compiled otherwise gave three of the lab's views alike to the bit.
pub fn same_light(kept: &Image, now: &Image) -> bool {
    const FEW: usize = 10_000;
    if kept.size != now.size {
        return false;
    }
    let differs = |(kept, now): &(&[f32; 3], &[f32; 3])| {
        (kept.iter().zip(*now))
            .any(|(&kept, &now)| (kept - now).abs() > 0.002 * kept.max(now) + 1e-6)
    };
    let pairs = kept.pixels.iter().zip(&now.pixels);
    let differ = pairs.filter(differs).count();
    let light = |image: &Image| {
        let channels = image.pixels.as_flattened().iter();
        channels.map(|&light| f64::from(light)).sum::<f64>()
    };
    let [kept_light, light] = [kept, now].map(light);
    differ * FEW <= kept.pixels.len() && (light - kept_light).abs() <= 0.001 * kept_light
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(size: [u32; 2], light: impl Fn(usize) -> f32) -> Image {
        let pixels = (0..(size[0] * size[1]) as usize).map(|at| [light(at), 0.5 * light(at), 0.0]);
        Image {
            size,
            pixels: pixels.collect(),
        }
    }

    /// A lost value is found at a corner and inside, and the sun's disk, which spreads, isn't one.
    #[test]
    fn a_pixel_no_light_makes_is_found() {
        let with = |bright: &[(usize, f32)]| {
            lit([5, 4], |at| {
                let own = bright.iter().find(|&&(of, _)| of == at);
                own.map_or(0.1, |&(_, light)| light)
            })
        };
        assert!(stray(&with(&[])).is_empty());
        assert_eq!(stray(&with(&[(13, 65_504.0)])), [13]);
        assert_eq!(stray(&with(&[(5, 65_504.0), (19, 65_504.0)])), [5, 19]);
        assert!(stray(&with(&[(13, 60_000.0)])).is_empty());
        assert!(stray(&with(&[(13, 65_504.0), (12, 9_000.0)])).is_empty());
    }

    /// A channel that lost its sum three quarters of the way through is found. A pixel no path of the
    /// second half lit isn't, nor one whose means round apart.
    #[test]
    fn a_sum_that_fell_is_found() {
        let half = lit([6, 3], |at| 0.2 + at as f32);
        // Its second half finds as much, and nothing in pixel 4, whose sum so stays as it was.
        let whole = lit([6, 3], |at| {
            (0.2 + at as f32) * if at == 4 { 0.5 * 0.9991 } else { 1.0 }
        });
        assert!(lost(&half, 2_048, &whole, 4_096).is_empty());
        let mut fell = whole.clone();
        fell.pixels[15][1] *= 0.25;
        assert_eq!(lost(&half, 2_048, &fell, 4_096), [15]);
        // It fell by over half, but the paths after a small first part bring that much back.
        assert!(lost(&half, 4, &fell, 4_096).is_empty());
        // All its light came by the first paths, and a half float holds the mean of them all to 0.3%.
        let [early, late] = [0.002_6, 0.002_6 / 256.0 * 0.997].map(|light| lit([1, 1], |_| light));
        assert!(lost(&early, 4, &late, 1_024).is_empty());
    }

    /// Rounding, a GPU's lost value and a few paths that part at an edge keep a view's light. A light
    /// a hundredth brighter, a small thing in it moved and one lamp's rare bright paths don't.
    #[test]
    fn the_same_paths_tell_whether_light_changed() {
        let size = [300, 200];
        let kept = lit(size, |at| 1.0 + (at % 7) as f32);
        assert!(same_light(&kept, &kept));
        let changed =
            |change: &dyn Fn(usize, f32) -> f32| lit(size, |at| change(at, 1.0 + (at % 7) as f32));
        let rounded = changed(&|at, light| light * if at % 2 == 0 { 1.0009 } else { 0.9991 });
        assert!(same_light(&kept, &rounded));
        let parted =
            changed(&|at, light| light * if at < 5 { 0.5 + 0.25 * at as f32 } else { 1.0 });
        assert!(same_light(&kept, &parted));
        assert!(!same_light(&kept, &changed(&|_, light| light * 1.01)));
        assert!(!same_light(
            &kept,
            &changed(&|at, light| light + f32::from(at < 40))
        ));
        let rare = changed(&|at, light| light + if at == 9 { 500.0 } else { 0.0 });
        assert!(!same_light(&kept, &rare));
        assert!(!same_light(
            &kept,
            &lit([50, 200], |at| 1.0 + (at % 7) as f32)
        ));
    }
}
