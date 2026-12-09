//! Correction: texels that would draw wrong between them and their neighbors.

use gg_core::math::DVec2;

use crate::field::{Run, median, within};

/// Points a patch is checked at, across and up.
pub(crate) const CHECKS: usize = 4;

/// How wide the pixels are that a patch is judged at, in texels: huge text's, where only the edge's
/// place shows, and those of text 12 pixels an em.
const PIXELS: [f64; 2] = [0.25, 4.0];

/// The least that a texel's patches draw wrong for it to be changed, in checks wholly wrong.
const WRONG: f64 = 0.5;

/// The least that a change puts right, in checks wholly wrong.
const RIGHTED: f64 = 0.1;

/// Makes a texel's channels its median, all three, where that draws the outline as well or better.
///
/// Between texels, the median of the interpolated channels can be far from each texel's median, and
/// draw a speck or a notch. A texel of equal channels draws as a plain distance does: its median
/// stays, but a corner beside it rounds off. So channels are made equal where the patches around
/// them then draw closer to the outline, which they don't at a corner.
///
/// They're also made equal where that changes nothing drawn, away from every corner. Fields
/// compress to about two thirds so.
///
/// `inside` says which checks are inside the outline, [`CHECKS`] a texel each way.
pub(crate) fn correct(
    texels: &mut [[u8; 4]],
    size: [usize; 2],
    range: f64,
    runs: &[Run],
    inside: &[bool],
) {
    let mut patches = Patches::find(texels, size, range);
    patches.measure(runs, size, inside);
    for at in 0..patches.all.len() {
        patches.all[at].wrong = patches.wrong(texels, at);
    }
    for at in 0..texels.len() {
        let [r, g, b, a] = texels[at];
        let median = r.min(g).max(r.max(g).min(b));
        let even = [median, median, median, a];
        let around = patches.around(at);
        if around == [None; 4] {
            texels[at] = even;
            continue;
        }
        let around = || around.iter().flatten().map(|&patch| patch as usize);
        let now: f64 = around().map(|patch| patches.all[patch].wrong).sum();
        if now < WRONG || texels[at] == even {
            continue;
        }
        texels[at] = even;
        let then: f64 = around().map(|patch| patches.wrong(texels, patch)).sum();
        if then > now - RIGHTED {
            texels[at] = [r, g, b, a];
            continue;
        }
        for patch in around() {
            patches.all[patch].wrong = patches.wrong(texels, patch);
        }
    }
}

/// The square between four texels' middles, which the sampler fills in from them.
struct Patch {
    /// The index of its lower left texel.
    at: usize,
    /// How far the outline is from each check, above 0 inside.
    real: [[f64; CHECKS]; CHECKS],
    /// How much of it draws wrong, in checks wholly wrong.
    wrong: f64,
}

/// A cell's patches that may draw wrong.
struct Patches {
    all: Vec<Patch>,
    /// Each texel's patch above and to its right, by its index in `all`.
    of: Vec<Option<u32>>,
    width: usize,
    range: f64,
}

/// How far into a patch, from 0 to 1, its check `index` is, across or up.
fn check(index: usize) -> f64 {
    (index as f64 + 0.5) / CHECKS as f64
}

impl Patches {
    /// The patches where no two channels agree on all four texels. Where two do, they are the
    /// median all over the patch, and interpolate as a plain distance does.
    fn find(texels: &[[u8; 4]], [width, height]: [usize; 2], range: f64) -> Self {
        let mut patches = Self {
            all: Vec::new(),
            of: vec![None; texels.len()],
            width,
            range,
        };
        if width < 2 || height < 2 {
            return patches;
        }
        for y in 0..height - 1 {
            for x in 0..width - 1 {
                let at = y * width + x;
                let four = patches.corners(at).map(|at| texels[at]);
                let agree = |a: usize, b: usize| four.iter().all(|texel| texel[a] == texel[b]);
                if !agree(0, 1) && !agree(1, 2) && !agree(0, 2) {
                    patches.of[at] = Some(patches.all.len() as u32);
                    patches.all.push(Patch {
                        at,
                        real: [[f64::INFINITY; CHECKS]; CHECKS],
                        wrong: 0.0,
                    });
                }
            }
        }
        patches
    }

    /// The texels that the patch above and to the right of texel `at` is between.
    fn corners(&self, at: usize) -> [usize; 4] {
        [at, at + 1, at + self.width, at + self.width + 1]
    }

    /// The patches that texel `at` is a corner of.
    ///
    /// The last texel of a row has no patch to its right. So for the first of a row, the one before
    /// it gives none.
    fn around(&self, at: usize) -> [Option<u32>; 4] {
        let before = [0, 1, self.width, self.width + 1];
        before.map(|before| self.of[at.checked_sub(before)?])
    }

    /// Finds how far the outline is from each check.
    fn measure(&mut self, runs: &[Run], [width, height]: [usize; 2], inside: &[bool]) {
        if self.all.is_empty() {
            return;
        }
        // Farther, a pixel as wide as the widest is covered whole or not at all.
        let reach = PIXELS[1] / 2.0;
        // A patch's checks are less than 0.71 of a texel from its middle.
        let most = reach + 0.71;
        for piece in runs.iter().flat_map(Run::measures) {
            // A patch's middle is a texel up and across from its texel's lower left corner.
            let [low, high] = piece.bounds(most).map(|corner| corner - 1.0);
            for y in within(low.y, high.y + 1.0, height) {
                for x in within(low.x, high.x + 1.0, width) {
                    let Some(patch) = self.of[y * width + x] else {
                        continue;
                    };
                    let middle = DVec2::new(x as f64, y as f64) + 1.0;
                    if piece.near(middle).squared > most * most {
                        continue;
                    }
                    for (row, checks) in self.all[patch as usize].real.iter_mut().enumerate() {
                        for (column, real) in checks.iter_mut().enumerate() {
                            let point = middle - 0.5 + DVec2::new(check(column), check(row));
                            *real = real.min(piece.near(point).squared);
                        }
                    }
                }
            }
        }
        for patch in &mut self.all {
            let (x, y) = (patch.at % width, patch.at / width);
            for (row, checks) in patch.real.iter_mut().enumerate() {
                // A patch starts half a texel into its texel.
                let up = y * CHECKS + CHECKS / 2 + row;
                let first = up * width * CHECKS + x * CHECKS + CHECKS / 2;
                for (real, &inside) in checks.iter_mut().zip(&inside[first..]) {
                    *real = if inside { real.sqrt() } else { -real.sqrt() };
                }
            }
        }
    }

    /// How much of `patch` draws wrong from `texels`, in checks wholly wrong.
    fn wrong(&self, texels: &[[u8; 4]], patch: usize) -> f64 {
        let patch = &self.all[patch];
        let distance = |byte: u8| (f64::from(byte) / 255.0 - 0.5) * self.range;
        let four = self.corners(patch.at).map(|at| texels[at].map(distance));
        let mut wrong = 0.0;
        for (row, checks) in patch.real.iter().enumerate() {
            for (column, &real) in checks.iter().enumerate() {
                let [r, g, b] = [0, 1, 2].map(|channel| {
                    let [a, b, c, d] = four.map(|texel| texel[channel]);
                    let low = a + (b - a) * check(column);
                    let high = c + (d - c) * check(column);
                    low + (high - low) * check(row)
                });
                let drawn = median(r, g, b);
                for pixel in PIXELS {
                    let covered = |distance: f64| (distance / pixel).clamp(-0.5, 0.5);
                    wrong += (covered(drawn) - covered(real)).abs();
                }
            }
        }
        wrong
    }
}
