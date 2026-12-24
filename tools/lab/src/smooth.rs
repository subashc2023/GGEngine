//! Scores of a view's smooth surfaces, such as its walls: patches of light, and light that changes
//! while the view stands still, which the [scores](mod@crate::score)' median block can't see.
//!
//! An eye finds a few percent of either on a plain wall, and neither on a texture or at an edge. So
//! only blocks count whose surroundings are one flat, evenly colored surface, by the view's normals
//! and base colors.

use gg_core::math::{Vec3, libm, linear_to_srgb};

use crate::Image;
use crate::score::{BLOCK, LUMA, blocks, blocks_by, floor, percentiles};

/// How many blocks round a block its surface goes on: 40 by 40 pixels in all.
const ROUND: usize = 2;

/// The most that a normal's axes may differ there: between blocks, 5 degrees' turn, and by their
/// standard deviation within one, 6 degrees'.
const TURNED: f32 = 0.087;
const ROUGH: f32 = 0.105;

/// The same of base colors' luminance, as a share of the block's own.
const COLORED: f32 = 0.06;

/// The least share of a view's blocks that says something of its smooth surfaces.
const LEAST: f32 = 0.01;

/// The Gaussians, in blocks, between which light is a patch: about 30 to 150 pixels across. Past
/// either end, less than half of it counts.
const FINE: f32 = 1.0;
const WIDE: f32 = 5.0;

/// The luminance of each of a picture's blocks.
#[derive(Clone, Debug)]
pub struct Blocks {
    /// The picture's, in pixels.
    size: [u32; 2],
    lit: Vec<f32>,
}

impl Blocks {
    pub fn of(image: &Image) -> Self {
        Self {
            size: image.size,
            lit: blocks(image).iter().map(|light| light.dot(LUMA)).collect(),
        }
    }
}

/// Which of a view's blocks show a smooth surface.
#[derive(Clone, Debug)]
pub struct Smooth {
    /// The view's, in pixels.
    size: [u32; 2],
    /// The blocks in a row.
    across: usize,
    kept: Vec<bool>,
}

impl Smooth {
    /// By the view's `base_color` and `normal`, as captures of those view modes store them, black
    /// where nothing is drawn; or that their sizes differ.
    pub fn of(color: &Image, normal: &Image) -> Result<Self, String> {
        let size = normal.size;
        if color.size != size || size.contains(&0) {
            return Err(format!("{:?} pixels aren't {size:?}", color.size));
        }
        let [across, down] = size.map(|side| (side as usize).div_ceil(BLOCK));
        let deviation = |mean: Vec3, square: Vec3| (square - mean * mean).max(Vec3::ZERO);
        // As stored, an axis near -1 hardly changes as the surface turns, so axes are read back.
        let axes = |stored: &[f32; 3]| stored.map(|axis| linear_to_srgb(axis) * 2.0 - 1.0);
        let turned = Image {
            size,
            pixels: normal.pixels.iter().map(axes).collect(),
        };
        let normals = blocks(&turned);
        let rough: Vec<f32> = (normals.iter().zip(blocks_by(&turned, |of| of * of)))
            .map(|(&mean, square)| deviation(mean, square).max_element().sqrt())
            .collect();
        // Luminance, its square, and whether something is drawn.
        let colors = blocks_by(color, |of| {
            let luma = of.dot(LUMA);
            Vec3::new(luma, luma * luma, 0.0)
        });
        let drawn = blocks_by(normal, |of| Vec3::splat(f32::from(of != Vec3::ZERO)));
        let kept = (0..across * down).map(|at| {
            let (x, y) = (at % across, at / across);
            // The picture's border may cut its blocks, and what goes on past it isn't known.
            if x == 0 || y == 0 || x + 1 == across || y + 1 == down {
                return false;
            }
            let rows = y.saturating_sub(ROUND)..(y + ROUND + 1).min(down);
            let round = rows.flat_map(|y| {
                let columns = x.saturating_sub(ROUND)..(x + ROUND + 1).min(across);
                columns.map(move |x| y * across + x)
            });
            let own = colors[at].x;
            let mut normal = [Vec3::INFINITY, Vec3::NEG_INFINITY];
            let mut color = [f32::INFINITY, f32::NEG_INFINITY];
            for at in round {
                let Vec3 {
                    x: mean, y: square, ..
                } = colors[at];
                let uneven = (square - mean * mean).max(0.0).sqrt();
                if drawn[at].x < 1.0 || rough[at] >= ROUGH || uneven >= COLORED * mean {
                    return false;
                }
                normal = [normal[0].min(normals[at]), normal[1].max(normals[at])];
                color = [color[0].min(mean), color[1].max(mean)];
            }
            (normal[1] - normal[0]).max_element() < TURNED && color[1] - color[0] < COLORED * own
        });
        Ok(Self {
            size,
            across,
            kept: kept.collect(),
        })
    }

    /// How uneven realtime's light is where the traced light is even: what nine tenths of the
    /// smooth blocks are within.
    ///
    /// It's a share of the realtime light round a block, and 0 for a view with next to no smooth
    /// surface.
    ///
    /// - `direct` is realtime's light straight from its lights, whose edges are no patches. It's
    ///   taken from both.
    /// - The rest counts at the sizes of patches, and only what goes past the traced light's, or
    ///   against it. So the traced light's grain adds next to nothing, and patches where the traced
    ///   light is as uneven, as close to a lamp, count little.
    /// - Light that realtime lacks isn't a patch: [`Scores`](crate::Scores) say that it's missing.
    ///
    /// Fails if a size isn't the view's, or no light was traced.
    pub fn patches(&self, realtime: &Image, traced: &Image, direct: &Image) -> Result<f32, String> {
        let [realtime, traced, direct] = [realtime, traced, direct].map(Blocks::of);
        for light in [&realtime, &traced, &direct] {
            self.fits(light)?;
        }
        let floor = floor(&traced.lit)?;
        if !self.says_something() {
            return Ok(0.0);
        }
        let round = self.blurred(&realtime.lit, WIDE);
        let uneven = |light: &Blocks| -> Vec<f32> {
            let rest = light.lit.iter().zip(&direct.lit);
            let rest: Vec<f32> = rest.map(|(light, direct)| light - direct).collect();
            let [fine, wide] = [FINE, WIDE].map(|sigma| self.blurred(&rest, sigma));
            (fine.iter().zip(&wide).zip(&round))
                .map(|((fine, wide), round)| (fine - wide) / (round + floor))
                .collect()
        };
        let pairs = uneven(&realtime).into_iter().zip(uneven(&traced));
        let past = self
            .of_kept(pairs)
            .map(|(ours, theirs)| (ours - ours.clamp(theirs.min(0.0), theirs.max(0.0))).abs());
        Ok(percentiles(past.collect())(0.9))
    }

    /// How much smooth blocks change from each of `shown` to the next: what 95% of the changes are
    /// within.
    ///
    /// Each is a share of the block's light. It's 0 for a view with next to no smooth surface.
    ///
    /// Fails if a size isn't the view's.
    pub fn change(&self, shown: &[Blocks]) -> Result<f32, String> {
        for picture in shown {
            self.fits(picture)?;
        }
        if !self.says_something() {
            return Ok(0.0);
        }
        let mut changes = Vec::new();
        for pair in shown.windows(2) {
            let [before, after] = [&pair[0].lit, &pair[1].lit];
            // Black all over doesn't change.
            let floor = floor(before).unwrap_or(f32::MIN_POSITIVE);
            let both = before.iter().zip(after);
            changes.extend(
                self.of_kept(both).map(|(before, after)| {
                    (after - before).abs() / (0.5 * (before + after) + floor)
                }),
            );
        }
        Ok(percentiles(changes)(0.95))
    }

    fn fits(&self, light: &Blocks) -> Result<(), String> {
        match light.size == self.size {
            true => Ok(()),
            false => Err(format!("{:?} pixels aren't {:?}", light.size, self.size)),
        }
    }

    fn says_something(&self) -> bool {
        let kept = self.kept.iter().filter(|&&kept| kept).count();
        kept as f32 >= LEAST * self.kept.len() as f32
    }

    /// Those of `items`, one a block, whose blocks are smooth.
    fn of_kept<T>(&self, items: impl Iterator<Item = T>) -> impl Iterator<Item = T> {
        let kept = self.kept.iter().zip(items);
        kept.filter_map(|(&kept, item)| kept.then_some(item))
    }

    /// The mean of `light` over the smooth blocks round each block, by a Gaussian of `sigma`
    /// blocks; 0 far from any.
    fn blurred(&self, light: &[f32], sigma: f32) -> Vec<f32> {
        let kept = self.kept.iter().map(|&kept| f32::from(kept));
        let kept: Vec<f32> = kept.collect();
        let light: Vec<f32> = light
            .iter()
            .zip(&kept)
            .map(|(of, kept)| of * kept)
            .collect();
        let [light, kept] = [light, kept].map(|of| {
            let down = of.len() / self.across;
            along(&along(&of, self.across, sigma), down, sigma)
        });
        (light.iter().zip(&kept))
            .map(|(light, kept)| light / kept.max(f32::MIN_POSITIVE))
            .collect()
    }
}

/// `of`, rows of `across`, blurred along them by a Gaussian of `sigma`. Its rows come out as
/// columns.
fn along(of: &[f32], across: usize, sigma: f32) -> Vec<f32> {
    let reach = (3.0 * sigma) as usize;
    let weight = |away: usize| {
        let away = away as f32 / sigma;
        libm::expf(-0.5 * away * away)
    };
    let weights: Vec<f32> = (0..=reach).map(weight).collect();
    let down = of.len() / across;
    let mut out = vec![0.0; of.len()];
    for (y, row) in of.chunks_exact(across).enumerate() {
        for x in 0..across {
            let from = x.saturating_sub(reach);
            let round = row[from..(x + reach + 1).min(across)].iter().zip(from..);
            out[x * down + y] = round.map(|(of, at)| of * weights[at.abs_diff(x)]).sum();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_4;

    use gg_core::math::srgb_to_linear;

    use super::*;

    const SIZE: [u32; 2] = [640, 480];

    fn picture(light: impl Fn(f32, f32) -> f32) -> Image {
        let pixels = (0..SIZE[0] * SIZE[1])
            .map(|at| [light((at % SIZE[0]) as f32, (at / SIZE[0]) as f32); 3])
            .collect();
        Image { size: SIZE, pixels }
    }

    /// A wall that fills the view.
    fn wall() -> Smooth {
        let [color, normal] = [0.8, 1.0].map(|of| picture(|_, _| of));
        Smooth::of(&color, &normal).expect("one size")
    }

    fn patches(realtime: &Image, traced: &Image) -> f32 {
        let direct = picture(|_, _| 0.0);
        (wall().patches(realtime, traced, &direct)).expect("comparable")
    }

    /// Light that falls off across the wall.
    fn ramp(x: f32, y: f32) -> f32 {
        1.0 + x / 640.0 + y / 960.0
    }

    /// Blobs `side` pixels across, up to 1 brighter and darker by turns.
    fn blobs(side: f32) -> impl Fn(f32, f32) -> f32 {
        let turn = std::f32::consts::PI / side;
        move |x, y| libm::sinf(x * turn) * libm::sinf(y * turn)
    }

    /// Noise that differs from pixel to pixel, from -1 to 1.
    fn grain(x: f32, y: f32) -> f32 {
        let bits = gg_core::math::lowbias32(x as u32 + y as u32 * SIZE[0] + 1);
        bits as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    /// Blobs a tenth brighter and darker score most of it, by how many blocks are near their
    /// middles, and by twice as much where they're twice as strong.
    #[test]
    fn blobs_on_a_smooth_ramp_score_their_strength() {
        let traced = picture(ramp);
        let of = |side: f32, strength: f32| {
            let blobs = blobs(side);
            let realtime = picture(|x, y| ramp(x, y) * (1.0 + strength * blobs(x, y)));
            patches(&realtime, &traced)
        };
        let tenth = of(56.0, 0.1);
        assert!((0.05..0.08).contains(&tenth), "{tenth}");
        let fifth = of(56.0, 0.2);
        assert!((fifth / tenth - 2.0).abs() < 0.1, "{fifth} of {tenth}");
        // At the ends of patches' sizes, about half of it counts.
        for side in [32.0, 140.0] {
            let half = of(side, 0.1) / tenth;
            assert!((0.45..0.75).contains(&half), "{side} pixels: {half}");
        }
        // As fine as grain, or as wide as the light's own falloff, they're no patches.
        for side in [4.0, 600.0] {
            let other = of(side, 0.1);
            assert!(other < 0.02, "{side} pixels: {other}");
        }
    }

    /// The traced light's noise scores next to nothing, against light without any and against light
    /// as uneven as its own. This noise is about what 4,096 paths a pixel leave in a room lit by
    /// lamps.
    #[test]
    fn grain_alone_scores_nothing() {
        let uneven = blobs(56.0);
        let shaped = |x: f32, y: f32| ramp(x, y) * (1.0 + 0.1 * uneven(x, y));
        for light in [&ramp as &dyn Fn(f32, f32) -> f32, &shaped] {
            let traced = picture(|x, y| light(x, y) * (1.0 + 0.5 * grain(x, y)));
            let score = patches(&picture(light), &traced);
            assert!(score < 0.012, "{score}");
        }
    }

    /// A lamp's cone ends at an edge in both, and what bounces of it too in the traced light. A
    /// realtime light without that bounced half has a stronger edge and no patches. Blobs in what
    /// bounces are patches still.
    #[test]
    fn edges_of_light_score_nothing() {
        let cone = |x: f32| 1.0 / (1.0 + libm::expf((x - 320.0) / 8.0));
        let direct = picture(|x, _| cone(x));
        let traced = picture(|x, _| 0.5 + 2.0 * cone(x));
        let score = |bounced: &dyn Fn(f32, f32) -> f32| {
            let realtime = picture(|x, y| cone(x) + bounced(x, y));
            (wall().patches(&realtime, &traced, &direct)).expect("comparable")
        };
        for even in [score(&|_, _| 0.25), score(&|x, _| 0.5 + cone(x))] {
            assert!(even < 0.002, "{even}");
        }
        let blobs = blobs(56.0);
        let uneven = score(&|x, y| 0.5 * (1.0 + 0.2 * blobs(x, y)));
        assert!(uneven > 0.03, "{uneven}");
    }

    /// Where two walls meet, at a texture, on a curve and where nothing is drawn, light may differ.
    #[test]
    fn only_smooth_surfaces_count() {
        let even = |of: f32| picture(move |_, _| of);
        let half = |x: f32| x < 320.0;
        let checks = |x: f32, y: f32| (x as u32 / 4 + y as u32 / 4).is_multiple_of(2);
        for (color, normal, rest) in [
            (
                even(0.8),
                picture(|x, _| if half(x) { 1.0 } else { 0.5 }),
                0.95,
            ),
            (
                picture(|x, y| if half(x) || checks(x, y) { 0.8 } else { 0.4 }),
                even(1.0),
                0.5,
            ),
            (
                even(0.8),
                picture(|x, _| if half(x) { 1.0 } else { x / 80.0 - 3.0 }),
                0.5,
            ),
            (even(0.8), picture(|x, _| f32::from(half(x))), 0.5),
        ] {
            let smooth = Smooth::of(&color, &normal).expect("one size");
            let count = smooth.kept.iter().filter(|&&kept| kept).count();
            let share = count as f32 / wall().kept.iter().filter(|&&kept| kept).count() as f32;
            assert!(
                (rest - 0.1..=rest + 0.01).contains(&share),
                "{share} isn't {rest}"
            );
            // Past the middle, where only the first goes on, light may do as it likes.
            let wild = picture(|x, y| {
                if x < 312.0 {
                    1.0
                } else {
                    1.0 + 0.9 * grain(x, y)
                }
            });
            let direct = even(0.0);
            if rest < 0.9 {
                let score = smooth.patches(&wild, &even(1.0), &direct);
                assert!(score.expect("comparable") < 1e-4);
            }
        }
        // A view of nothing but texture has no score.
        let texture = picture(|x, y| if checks(x, y) { 0.8 } else { 0.4 });
        let none = Smooth::of(&texture, &even(1.0)).expect("one size");
        let blobs = blobs(56.0);
        let uneven = picture(|x, y| 1.0 + 0.5 * blobs(x, y));
        assert_eq!(none.patches(&uneven, &even(1.0), &even(0.0)), Ok(0.0));
        assert_eq!(none.change(&[&uneven, &even(1.0)].map(Blocks::of)), Ok(0.0));
    }

    /// A curved surface counts by how fast it turns, whichever way it faces.
    #[test]
    fn surfaces_count_alike_whichever_way_they_face() {
        let color = picture(|_, _| 0.8);
        // The blocks that count of a cylinder of `radius` pixels, seen from one side or the other.
        let kept = |radius: f32, side: f32| {
            let stored = |axis: f32| srgb_to_linear(axis * side * 0.5 + 0.5);
            let pixels = (0..SIZE[0] * SIZE[1]).map(|at| {
                let turn = FRAC_PI_4 + ((at % SIZE[0]) as f32 - 320.0) / radius;
                [libm::cosf(turn), libm::sinf(turn), 0.0].map(stored)
            });
            let normal = Image {
                size: SIZE,
                pixels: pixels.collect(),
            };
            let smooth = Smooth::of(&color, &normal).expect("one size");
            smooth.kept.iter().filter(|&&kept| kept).count()
        };
        for side in [1.0, -1.0] {
            assert_eq!(kept(150.0, side), 0);
            assert_eq!(kept(1_000.0, side), kept(f32::INFINITY, side));
        }
    }

    /// Light that goes up and down by 2% changes by 2% each time, however far it strays in all, and
    /// light that drifts changes little from one to the next and more over them all.
    #[test]
    fn changes_are_from_each_to_the_next() {
        let at = |light: f32| Blocks::of(&picture(|x, y| light * ramp(x, y)));
        let change = |frames: &[Blocks]| wall().change(frames).expect("one size");
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.03 * b, "{a} isn't {b}");
        near(change(&[1.0, 1.02, 1.0, 1.02].map(at)), 0.02);
        let drifting: Vec<Blocks> = (0..=10_u8)
            .map(|frame| at(1.0 + 0.01 * f32::from(frame)))
            .collect();
        near(change(&drifting), 0.01);
        near(change(&[at(1.0), at(1.1)]), 0.1 / 1.05);
        assert_eq!(wall().change(&[at(1.0), at(1.0)]), Ok(0.0));
        assert_eq!(wall().change(&[at(0.0), at(0.0)]), Ok(0.0));
    }

    #[test]
    fn unlike_pictures_are_refused() {
        let small = Image {
            size: [8, 8],
            pixels: vec![[1.0; 3]; 64],
        };
        let whole = picture(|_, _| 1.0);
        assert!(Smooth::of(&small, &whole).is_err());
        assert!(wall().patches(&small, &whole, &whole).is_err());
        assert!(
            wall()
                .patches(&whole, &picture(|_, _| 0.0), &whole)
                .is_err()
        );
        assert!(wall().change(&[Blocks::of(&small)]).is_err());
    }
}
