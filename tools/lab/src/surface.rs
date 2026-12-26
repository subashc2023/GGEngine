//! What a view's blocks show, by the view's normals and base colors, and the scores that need it:
//! patches of light, and light that changes while the view stands still.
//!
//! An eye finds a few percent of either on a plain wall, less of it on a texture and least at an
//! edge. So each kind of surface has scores of its own, and a view with next to none of a kind has
//! none of its scores.

use std::collections::BTreeMap;

use gg_core::math::{Vec3, libm, linear_to_srgb};

use crate::Image;
use crate::score::{BLOCK, LUMA, blocks, blocks_by, floor, log_error, percentiles};

/// How many blocks round a block a smooth surface goes on: 40 by 40 pixels in all.
const ROUND: usize = 2;

/// The most that a smooth surface's normal may differ there in any axis: between blocks, 5 degrees'
/// turn, and by its standard deviation within one, 6 degrees'.
const TURNED: f32 = 0.087;
const ROUGH: f32 = 0.105;

/// The same of base colors' luminance, as a share of the block's own.
const COLORED: f32 = 0.06;

/// The least that a mesh's own normal differs at an edge, between a block and those beside it and
/// by its standard deviation within one: 30 degrees' turn.
const CORNER: f32 = 0.5;
const BROKEN: f32 = 0.25;

/// The least share of the blocks that show something that says something of a kind of surface.
const LEAST: f32 = 0.01;

/// The Gaussians, in blocks, between which uneven light is a patch: about 30 to 150 pixels across,
/// and to 600, as wide as probes' cells look from up close. Past either end, less than half of it
/// counts.
const FINE: f32 = 1.0;
const WIDE: [f32; 2] = [5.0, 20.0];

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

/// What a block shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One flat, evenly colored surface, all round it too.
    Smooth,
    /// A texture, bumps or a curve.
    Textured,
    /// Where a surface ends or turns a corner, as leaves do all over.
    Edge,
}

/// How much blocks change from each of some pictures to the next: what 95% of a pair's changes are
/// within, a share of the block's light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Change {
    /// The mean over the pairs, and the worst of them.
    pub mean: f32,
    pub worst: f32,
}

/// What each of a view's blocks shows.
#[derive(Clone, Debug)]
pub struct Surfaces {
    /// The view's, in pixels.
    size: [u32; 2],
    /// The blocks in a row.
    across: usize,
    /// None where nothing is drawn over half of a block.
    kinds: Vec<Option<Kind>>,
}

impl Surfaces {
    /// By the view's `base_color`, `normal` and `vertex_normal`, as captures of those view modes
    /// store them, black where nothing is drawn; or that their sizes differ.
    pub fn of(color: &Image, normal: &Image, vertex_normal: &Image) -> Result<Self, String> {
        let size = normal.size;
        for image in [color, vertex_normal] {
            if image.size != size || size.contains(&0) {
                return Err(format!("{:?} pixels aren't {size:?}", image.size));
            }
        }
        let [across, down] = size.map(|side| (side as usize).div_ceil(BLOCK));
        let [normals, own_normals] = [normal, vertex_normal].map(Turns::of);
        // Luminance, its square, and whether something is drawn: unlit things have no normal, and
        // black ones no color.
        let colors = blocks_by(color, |of| {
            let luma = of.dot(LUMA);
            Vec3::new(luma, luma * luma, 0.0)
        });
        let covered = Image {
            size,
            pixels: (color.pixels.iter().zip(&vertex_normal.pixels))
                .map(|(color, normal)| [f32::from(*color != [0.0; 3] || *normal != [0.0; 3]); 3])
                .collect(),
        };
        let drawn: Vec<f32> = blocks(&covered).iter().map(|share| share.x).collect();
        // The blocks within `reach` of one, that one among them.
        let round = |at: usize, reach: usize| {
            let (x, y) = (at % across, at / across);
            let rows = y.saturating_sub(reach)..(y + reach + 1).min(down);
            rows.flat_map(move |y| {
                let columns = x.saturating_sub(reach)..(x + reach + 1).min(across);
                columns.map(move |x| y * across + x)
            })
        };
        let smooth = |at: usize| {
            let (x, y) = (at % across, at / across);
            // The picture's border may cut its blocks, and what goes on past it isn't known.
            if x == 0 || y == 0 || x + 1 == across || y + 1 == down {
                return false;
            }
            let mut color = [f32::INFINITY, f32::NEG_INFINITY];
            for at in round(at, ROUND) {
                let Vec3 {
                    x: mean, y: square, ..
                } = colors[at];
                let uneven = (square - mean * mean).max(0.0).sqrt();
                if drawn[at] < 1.0 || normals.rough[at] >= ROUGH || uneven >= COLORED * mean {
                    return false;
                }
                color = [color[0].min(mean), color[1].max(mean)];
            }
            normals.range(round(at, ROUND)) < TURNED && color[1] - color[0] < COLORED * colors[at].x
        };
        let edge = |at: usize| {
            round(at, 1).any(|at| drawn[at] < 1.0 || own_normals.rough[at] > BROKEN)
                || own_normals.range(round(at, 1)) > CORNER
        };
        let kinds = (0..across * down).map(|at| match drawn[at] {
            ..0.5 => None,
            _ if smooth(at) => Some(Kind::Smooth),
            _ if edge(at) => Some(Kind::Edge),
            _ => Some(Kind::Textured),
        });
        Ok(Self {
            size,
            across,
            kinds: kinds.collect(),
        })
    }

    /// Whether each block shows something, row by row.
    pub fn drawn(&self) -> impl Iterator<Item = bool> {
        self.kinds.iter().map(Option::is_some)
    }

    /// Whether the pixel at `at`, counted row by row, is in a block that shows something.
    pub fn draws(&self, at: usize) -> bool {
        let width = self.size[0] as usize;
        self.kinds[at / width / BLOCK * self.across + at % width / BLOCK].is_some()
    }

    /// The things a view shows by `ids`, an image of a color a thing: each one's blocks, counted row
    /// by row, the largest first. Those of less than a hundredth of what's drawn are left out.
    ///
    /// A block is the thing's at its middle. Fails if the size isn't the view's.
    pub fn things(&self, ids: &Image) -> Result<Vec<Vec<usize>>, String> {
        self.fits(ids.size)?;
        let mut things: BTreeMap<[u32; 3], Vec<usize>> = BTreeMap::new();
        for (at, _) in self.drawn().enumerate().filter(|&(_, drawn)| drawn) {
            let [x, y] = self.middle(at).map(|side| side as usize);
            let id = ids.pixels[y * self.size[0] as usize + x].map(f32::to_bits);
            // Black is nothing's.
            if id != [0; 3] {
                things.entry(id).or_default().push(at);
            }
        }
        let drawn = self.drawn().filter(|&drawn| drawn).count();
        let mut things: Vec<_> = (things.into_values())
            .filter(|blocks| blocks.len() * 100 >= drawn)
            .collect();
        things.sort_by_key(|blocks| std::cmp::Reverse(blocks.len()));
        Ok(things)
    }

    /// The column and row of the pixel at the middle of the block at `at`, counted row by row.
    pub fn middle(&self, at: usize) -> [u32; 2] {
        let middle = |block: usize, side: u32| {
            let from = (block * BLOCK) as u32;
            u32::midpoint(from, side.min(from + BLOCK as u32))
        };
        let [width, height] = self.size;
        [
            middle(at % self.across, width),
            middle(at / self.across, height),
        ]
    }

    /// How unevenly realtime's light is off over the blocks that show a `kind` of surface: what 90%
    /// and 99% of them are within, or none for a view with next to no such block.
    ///
    /// It's of the natural log of `realtime` over `traced`, so light that's off alike all over, a
    /// texture that both show and the traced light's own falloff add nothing. A block counts by how
    /// far that log is from its mean round the block, by the size of patch that shows it most.
    ///
    /// Fails if a size isn't the view's, or no light was traced.
    pub fn patches(
        &self,
        kind: Kind,
        realtime: &Image,
        traced: &Image,
    ) -> Result<Option<[f32; 2]>, String> {
        let [realtime, traced] = [realtime, traced].map(Blocks::of);
        for light in [&realtime, &traced] {
            self.fits(light.size)?;
        }
        let drawn = self.drawn().zip(&traced.lit);
        let floor = floor(drawn.filter_map(|(drawn, &lit)| drawn.then_some(lit)))?;
        if !self.says_something(kind) {
            return Ok(None);
        }
        let off: Vec<f32> = (realtime.lit.iter().zip(&traced.lit))
            .map(|(&ours, &theirs)| log_error(ours, theirs, floor))
            .collect();
        let fine = self.blurred(&off, FINE, kind);
        let wide = WIDE.map(|sigma| self.blurred(&off, sigma, kind));
        let uneven = (0..off.len()).map(|at| {
            let past = |wide: &Vec<f32>| (fine[at] - wide[at]).abs();
            past(&wide[0]).max(past(&wide[1]))
        });
        let within = percentiles(self.showing(kind, uneven).collect());
        Ok(Some([within(0.9), within(0.99)]))
    }

    /// How much realtime's light differs from pixel to pixel on smooth surfaces, where the right
    /// light hardly does: the median of the smooth blocks' standard deviations over their means, or
    /// none for a view with next to no such block.
    ///
    /// Fails if the size isn't the view's.
    pub fn grain(&self, realtime: &Image) -> Result<Option<f32>, String> {
        self.fits(realtime.size)?;
        if !self.says_something(Kind::Smooth) {
            return Ok(None);
        }
        let lit = blocks_by(realtime, |light| {
            let luma = light.dot(LUMA);
            Vec3::new(luma, luma * luma, 0.0)
        });
        let grain = lit.iter().map(|lit| {
            let square = (lit.y - lit.x * lit.x).max(0.0);
            square.sqrt() / lit.x.max(f32::MIN_POSITIVE)
        });
        Ok(Some(percentiles(
            self.showing(Kind::Smooth, grain).collect(),
        )(0.5)))
    }

    /// How much the blocks that show a `kind` of surface change from each of `shown` to the next, or
    /// none for a view with next to no such block.
    ///
    /// Fails if a size isn't the view's, or `shown` holds fewer than two.
    pub fn change(&self, kind: Kind, shown: &[Blocks]) -> Result<Option<Change>, String> {
        for picture in shown {
            self.fits(picture.size)?;
        }
        if shown.len() < 2 {
            return Err("one picture doesn't change".to_owned());
        }
        if !self.says_something(kind) {
            return Ok(None);
        }
        let pairs = shown.windows(2).map(|pair| {
            let [before, after] = [&pair[0].lit, &pair[1].lit];
            // Black all over doesn't change.
            let floor = floor(before.iter().copied()).unwrap_or(f32::MIN_POSITIVE);
            let changes = before
                .iter()
                .zip(after)
                .map(|(before, after)| (after - before).abs() / (0.5 * (before + after) + floor));
            percentiles(self.showing(kind, changes).collect())(0.95)
        });
        let pairs: Vec<f32> = pairs.collect();
        Ok(Some(Change {
            mean: pairs.iter().sum::<f32>() / pairs.len() as f32,
            worst: pairs.into_iter().fold(0.0, f32::max),
        }))
    }

    /// Leaves out what a game's UI covers, which neither light nor motion changes: the blocks where
    /// `seen`, the view as shown, isn't as bright as `bare`, the same without the UI, and those beside
    /// them.
    ///
    /// Fails if a size isn't the view's.
    pub fn leave_out_ui(&mut self, seen: &Blocks, bare: &Blocks) -> Result<(), String> {
        /// The least that a UI changes a block's brightness, as a display encodes it: 5 levels of 255.
        const LEAST: f32 = 0.02;
        for picture in [seen, bare] {
            self.fits(picture.size)?;
        }
        let shown = seen.lit.iter().zip(&bare.lit);
        let covered = shown.enumerate().filter(|(_, (seen, bare))| {
            (linear_to_srgb(**seen) - linear_to_srgb(**bare)).abs() > LEAST
        });
        for (at, _) in covered {
            let (x, y) = (at % self.across, at / self.across);
            let from = y.saturating_sub(1);
            let rows = self.kinds.chunks_mut(self.across).skip(from);
            for row in rows.take(y + 2 - from) {
                row[x.saturating_sub(1)..(x + 2).min(self.across)].fill(None);
            }
        }
        Ok(())
    }

    /// How far `light` is from `other`, as [`Scores`](crate::Scores) counts it, in each block that
    /// shows something.
    ///
    /// Fails if a size isn't the view's, or `other` is black.
    pub(crate) fn apart(&self, light: &Blocks, other: &Blocks) -> Result<Vec<f32>, String> {
        for picture in [light, other] {
            self.fits(picture.size)?;
        }
        let drawn = |of: &'_ Blocks| -> Vec<f32> {
            let drawn = self.drawn().zip(&of.lit);
            drawn
                .filter_map(|(drawn, &lit)| drawn.then_some(lit))
                .collect()
        };
        let [light, other] = [light, other].map(drawn);
        let floor = floor(other.iter().copied())?;
        let off = light.iter().zip(&other);
        Ok(off
            .map(|(&light, &other)| log_error(light, other, floor).abs())
            .collect())
    }

    /// Fails if `size` isn't the view's.
    pub(crate) fn fits(&self, size: [u32; 2]) -> Result<(), String> {
        match size == self.size {
            true => Ok(()),
            false => Err(format!("{size:?} pixels aren't {:?}", self.size)),
        }
    }

    /// Whether enough of the blocks that show something show `kind` for a score of it.
    fn says_something(&self, kind: Kind) -> bool {
        let drawn = self.drawn().filter(|&drawn| drawn).count();
        let shown = self.showing(kind, self.kinds.iter()).count();
        shown > 0 && shown as f32 >= LEAST * drawn as f32
    }

    /// Those of `items`, one a block, whose blocks show `kind`.
    fn showing<T>(&self, kind: Kind, items: impl Iterator<Item = T>) -> impl Iterator<Item = T> {
        let kinds = self.kinds.iter().zip(items);
        kinds.filter_map(move |(&of, item)| (of == Some(kind)).then_some(item))
    }

    /// The mean of `values` over the blocks of `kind` round each block, by a Gaussian of `sigma`
    /// blocks; 0 far from any.
    fn blurred(&self, values: &[f32], sigma: f32, kind: Kind) -> Vec<f32> {
        let kept = self.kinds.iter().map(|&of| f32::from(of == Some(kind)));
        let kept: Vec<f32> = kept.collect();
        let values: Vec<f32> = (values.iter().zip(&kept))
            .map(|(of, kept)| of * kept)
            .collect();
        let [values, kept] = [values, kept].map(|of| {
            let down = of.len() / self.across;
            along(&along(&of, self.across, sigma), down, sigma)
        });
        (values.iter().zip(&kept))
            .map(|(of, kept)| of / kept.max(f32::MIN_POSITIVE))
            .collect()
    }
}

/// An image of normals, by its blocks.
struct Turns {
    mean: Vec<Vec3>,
    /// The largest of the axes' standard deviations within each.
    rough: Vec<f32>,
}

impl Turns {
    fn of(stored: &Image) -> Self {
        // As stored, an axis near -1 hardly changes as the surface turns, so axes are read back.
        let axes = |stored: &[f32; 3]| stored.map(|axis| linear_to_srgb(axis) * 2.0 - 1.0);
        let turned = Image {
            size: stored.size,
            pixels: stored.pixels.iter().map(axes).collect(),
        };
        let mean = blocks(&turned);
        let rough = (mean.iter().zip(blocks_by(&turned, |of| of * of)))
            .map(|(&mean, square)| (square - mean * mean).max(Vec3::ZERO).max_element().sqrt())
            .collect();
        Self { mean, rough }
    }

    /// The most that any axis differs between the `blocks`.
    fn range(&self, blocks: impl Iterator<Item = usize>) -> f32 {
        let ends = blocks.fold([Vec3::INFINITY, Vec3::NEG_INFINITY], |[least, most], at| {
            [least.min(self.mean[at]), most.max(self.mean[at])]
        });
        (ends[1] - ends[0]).max_element()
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
    fn wall() -> Surfaces {
        let [color, normal] = [0.8, 1.0].map(|of| picture(|_, _| of));
        Surfaces::of(&color, &normal, &normal).expect("one size")
    }

    /// The wall's patches at 90% and 99% of its blocks.
    fn patches(realtime: &Image, traced: &Image) -> [f32; 2] {
        let patches = wall().patches(Kind::Smooth, realtime, traced);
        patches.expect("comparable").expect("a smooth wall")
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

    /// Bars over the picture leave out their own blocks and those round them.
    #[test]
    fn a_games_ui_covers_what_it_draws_over() {
        let bare = picture(ramp);
        let seen = picture(|x, y| match (x, y) {
            (80.0..160.0, 400.0..416.0) | (80.0..160.0, 0.0..8.0) => 0.1,
            _ => ramp(x, y),
        });
        let mut wall = wall();
        let [seen, bare] = [seen, bare].map(|picture| Blocks::of(&picture));
        wall.leave_out_ui(&bare, &bare).expect("one size");
        assert!(wall.drawn().all(|drawn| drawn));
        wall.leave_out_ui(&seen, &bare).expect("one size");
        // 10 by 2 blocks, and one more on every side, and a row of 10 at the picture's top.
        assert_eq!(wall.drawn().filter(|&drawn| !drawn).count(), 12 * (4 + 2));
        assert!(!wall.draws(399 * 640 + 79) && wall.draws(391 * 640 + 79));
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
        let [tenth, worst] = of(56.0, 0.1);
        assert!((0.05..0.08).contains(&tenth), "{tenth}");
        assert!((tenth..0.1).contains(&worst), "{worst}");
        let [fifth, _] = of(56.0, 0.2);
        assert!((fifth / tenth - 2.0).abs() < 0.1, "{fifth} of {tenth}");
        // At the small end of patches' sizes, about half of it counts, and up to 300 pixels most.
        for (side, share) in [(32.0, 0.45..0.75), (140.0, 0.8..1.5), (300.0, 0.7..1.5)] {
            let of = of(side, 0.1)[0] / tenth;
            assert!(share.contains(&of), "{side} pixels: {of}");
        }
        let [grain, _] = of(4.0, 0.1);
        assert!(grain < 0.02, "as fine as grain: {grain}");
    }

    /// Light that's off alike all over scores nothing, nor does unevenness that both have. The same
    /// unevenness the other way round, or in the traced light alone, is as bad as in realtime's.
    #[test]
    fn only_the_difference_is_patchy() {
        let blobs = blobs(56.0);
        let uneven = |by: f32| picture(|x, y| ramp(x, y) * (1.0 + by * blobs(x, y)));
        for same in [
            patches(&picture(|x, y| 0.8 * ramp(x, y)), &picture(ramp)),
            patches(&uneven(0.1), &uneven(0.1)),
        ] {
            assert!(same[1] < 0.003, "{same:?}");
        }
        let [one, _] = patches(&uneven(0.05), &picture(ramp));
        let [lacking, _] = patches(&picture(ramp), &uneven(0.05));
        let [against, _] = patches(&uneven(-0.05), &uneven(0.05));
        assert!((lacking / one - 1.0).abs() < 0.1, "{lacking} isn't {one}");
        assert!((against / one - 2.0).abs() < 0.1, "{against} of {one}");
    }

    /// The traced light's noise scores no more than an eye finds, against light without any and
    /// against light as uneven as its own. This noise is over what 4,096 paths a pixel leave in a
    /// room lit by lamps, 22%.
    #[test]
    fn grain_alone_makes_no_patches() {
        let uneven = blobs(56.0);
        let shaped = |x: f32, y: f32| ramp(x, y) * (1.0 + 0.1 * uneven(x, y));
        for light in [&ramp as &dyn Fn(f32, f32) -> f32, &shaped] {
            let traced = picture(|x, y| light(x, y) * (1.0 + 0.5 * grain(x, y)));
            let [score, _] = patches(&picture(light), &traced);
            assert!(score < 0.02, "{score}");
        }
    }

    /// Noise from -1 to 1 has a standard deviation of 1 over the root of 3, and light's falloff adds
    /// next to none.
    #[test]
    fn grain_is_what_differs_from_pixel_to_pixel() {
        let of = |by: f32| {
            let lit = picture(|x, y| ramp(x, y) * (1.0 + by * grain(x, y)));
            (wall().grain(&lit).expect("one size")).expect("a smooth wall")
        };
        assert!(of(0.0) < 0.004, "{}", of(0.0));
        let expected = 0.2 / 3.0_f32.sqrt();
        assert!((of(0.2) / expected - 1.0).abs() < 0.05, "{}", of(0.2));
    }

    /// Where two walls meet, at a texture, on a curve and where nothing is drawn, blocks are of
    /// other kinds, and light there may do as it likes.
    #[test]
    fn each_block_is_of_what_it_shows() {
        let even = |of: f32| picture(move |_, _| of);
        let half = |x: f32| x < 320.0;
        let checks = |x: f32, y: f32| (x as u32 / 4 + y as u32 / 4).is_multiple_of(2);
        let count = |surfaces: &Surfaces, kind: Option<Kind>| {
            surfaces.kinds.iter().filter(|&&of| of == kind).count()
        };
        let all = count(&wall(), Some(Kind::Smooth));
        for (color, normal, rest, share) in [
            (
                even(0.8),
                picture(|x, _| if half(x) { 1.0 } else { 0.5 }),
                Some(Kind::Edge),
                0.025,
            ),
            (
                picture(|x, y| if half(x) || checks(x, y) { 0.8 } else { 0.4 }),
                even(1.0),
                Some(Kind::Textured),
                0.5,
            ),
            (
                even(0.8),
                picture(|x, _| if half(x) { 1.0 } else { x / 80.0 - 3.0 }),
                Some(Kind::Textured),
                0.5,
            ),
            (
                picture(|x, _| 0.8 * f32::from(half(x))),
                picture(|x, _| f32::from(half(x))),
                None,
                0.5,
            ),
        ] {
            let surfaces = Surfaces::of(&color, &normal, &normal).expect("one size");
            let near = |count: usize, share: f32| {
                let of = count as f32 / all as f32;
                assert!((of - share).abs() < 0.12, "{of} isn't {share}");
            };
            near(count(&surfaces, rest), share);
            near(
                count(&surfaces, Some(Kind::Smooth)),
                if share < 0.5 { 0.95 } else { 0.5 },
            );
            if share < 0.5 {
                continue;
            }
            // Past the middle, where only the first goes on.
            let wild = picture(|x, y| match x < 312.0 {
                true => 1.0,
                false => 1.0 + 0.9 * grain(x, y),
            });
            let still = [&even(1.0), &wild].map(Blocks::of);
            let patches = surfaces.patches(Kind::Smooth, &wild, &even(1.0));
            assert!(patches.expect("comparable").expect("a wall")[1] < 1e-4);
            let change = surfaces.change(Kind::Smooth, &still).expect("one size");
            assert!(change.expect("a wall").worst < 1e-4);
            assert!(surfaces.grain(&wild).expect("one size").expect("a wall") < 1e-4);
            if rest == Some(Kind::Textured) {
                let change = surfaces.change(Kind::Textured, &still).expect("one size");
                assert!(change.expect("a texture").worst > 0.05);
            }
        }
    }

    /// A view without a kind of surface has no score of it, which isn't a good one.
    #[test]
    fn what_a_view_lacks_has_no_score() {
        let texture = picture(|x, y| {
            if (x as u32 / 4 + y as u32 / 4).is_multiple_of(2) {
                0.8
            } else {
                0.4
            }
        });
        let even = picture(|_, _| 1.0);
        let surfaces = Surfaces::of(&texture, &even, &even).expect("one size");
        let blobs = blobs(56.0);
        let uneven = picture(|x, y| 1.0 + 0.5 * blobs(x, y));
        let still = [&uneven, &even].map(Blocks::of);
        assert_eq!(surfaces.patches(Kind::Smooth, &uneven, &even), Ok(None));
        assert_eq!(surfaces.change(Kind::Smooth, &still), Ok(None));
        assert_eq!(surfaces.change(Kind::Edge, &still), Ok(None));
        assert_eq!(surfaces.grain(&uneven), Ok(None));
        let patches = surfaces.patches(Kind::Textured, &uneven, &even);
        assert!(patches.expect("comparable").expect("a texture")[0] > 0.2);
    }

    /// Things are told apart by their IDs, the largest first, without what's small, what has none and
    /// where nothing is drawn.
    #[test]
    fn a_view_is_of_things() {
        let even = |of: f32| picture(move |_, _| of);
        let drawn = picture(|x, _| f32::from(x < 560.0));
        let surfaces = Surfaces::of(&drawn, &drawn, &drawn).expect("one size");
        let ids = picture(|x, y| match (x as u32, y as u32) {
            (..16, ..16) => 0.9,
            (..160, _) => 0.0,
            (..320, _) => 0.3,
            _ => 0.1,
        });
        let things = surfaces.things(&ids).expect("one size");
        let sizes: Vec<_> = things.iter().map(Vec::len).collect();
        assert_eq!(sizes, [30 * 60, 20 * 60]);
        let [x, y] = surfaces.middle(things[1][20]);
        assert_eq!([x, y], [164, 12]);

        let traced = even(1.0);
        let realtime = picture(|x, _| if x < 320.0 { 2.0 } else { 1.0 });
        let scores = crate::score::score_things(&realtime, &traced, &surfaces, &things);
        let [right, left] = scores.expect("comparable")[..] else {
            panic!("two things");
        };
        assert!(right.mean < 1e-6 && (left.light - 2.0).abs() < 1e-6);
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
            let surfaces = Surfaces::of(&color, &normal, &normal).expect("one size");
            let kinds = surfaces.kinds.iter();
            kinds.filter(|&&kind| kind == Some(Kind::Smooth)).count()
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
        let change = |frames: &[Blocks]| {
            let change = wall().change(Kind::Smooth, frames).expect("one size");
            change.expect("a smooth wall").mean
        };
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.03 * b, "{a} isn't {b}");
        near(change(&[1.0, 1.02, 1.0, 1.02].map(at)), 0.02);
        let drifting: Vec<Blocks> = (0..=10_u8)
            .map(|frame| at(1.0 + 0.01 * f32::from(frame)))
            .collect();
        near(change(&drifting), 0.01 / 1.05);
        near(change(&[at(1.0), at(1.1)]), 0.1 / 1.05);
        for still in [1.0, 0.0] {
            assert!(change(&[at(still), at(still)]).abs() < f32::EPSILON);
        }
    }

    /// One picture of 17, a tenth of whose wall is a fifth brighter, is the worst change, and hardly
    /// moves the mean.
    #[test]
    fn a_flash_in_one_picture_shows() {
        let still = Blocks::of(&picture(ramp));
        let flash = |x: f32, y: f32| ramp(x, y) * if x < 80.0 { 1.2 } else { 1.0 };
        let mut film = vec![still; 17];
        film[8] = Blocks::of(&picture(flash));
        let change = wall().change(Kind::Smooth, &film).expect("one size");
        let Change { mean, worst } = change.expect("a smooth wall");
        assert!((worst - 0.2 / 1.1).abs() < 0.005, "{worst}");
        assert!((mean - worst / 8.0).abs() < 1e-3, "{mean}");
    }

    #[test]
    fn unlike_pictures_are_refused() {
        let small = Image {
            size: [8, 8],
            pixels: vec![[1.0; 3]; 64],
        };
        let whole = picture(|_, _| 1.0);
        assert!(Surfaces::of(&small, &whole, &whole).is_err());
        assert!(Surfaces::of(&whole, &whole, &small).is_err());
        let patches = |realtime, traced| wall().patches(Kind::Smooth, realtime, traced);
        assert!(patches(&small, &whole).is_err());
        assert!(patches(&whole, &picture(|_, _| 0.0)).is_err());
        assert!(wall().grain(&small).is_err());
        let small = Blocks::of(&small);
        assert!(
            wall()
                .change(Kind::Smooth, &[small.clone(), small])
                .is_err()
        );
        assert!(wall().change(Kind::Smooth, &[Blocks::of(&whole)]).is_err());
    }
}
