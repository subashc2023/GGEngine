//! A view as it's played: how its light settles after a cut to it, what its picture loses as the
//! view moves, and what its light is where something always moves.
//!
//! A moving view is held to its own picture from the same place, held still, because what moving
//! costs is apart from how right the light is. The rest is held to the paths, or to where the view's
//! own light ends.

use gg_core::math::{libm, linear_to_srgb};

use crate::score::{LUMA, finite, percentiles, score};
use crate::surface::{Blocks, Kind};
use crate::{Image, Surfaces, flip};

/// The frames a second by which frames are given as seconds: a display's.
const RATE: f32 = 60.0;

/// The most that nine tenths of the blocks differ by from where they end, once light has settled.
const STEADY: f32 = 0.02;

/// Scores by their columns' names, for [`Row::set`](crate::table::Row::set).
pub type Named = Vec<(&'static str, Option<f32>)>;

/// How a view settles, by its light at some frames past the cut to it.
///
/// `course` holds those in their order: the first as the engine calls the light settled, which is when
/// a fade over the cut lifts, and the last long after.
///
/// - `shows`: the seconds to the first.
/// - `drift`: how far the first is from the last.
/// - `settles`: the seconds until the light stays within 0.02 of the last, between two captures by the
///   log of their frames.
///
/// Fails if a size isn't the view's, or the last is black.
///
/// # Panics
///
/// - `course` is empty.
pub fn settling(surfaces: &Surfaces, course: &[(u64, Blocks)]) -> Result<Named, String> {
    let (_, last) = course.last().expect("a view has light");
    let off = course.iter().map(|(_, light)| {
        let off = surfaces.apart(light, last)?;
        Ok(percentiles(off)(0.9))
    });
    let off: Vec<f32> = off.collect::<Result<_, String>>()?;
    let frame = |at: usize| course[at].0.max(1) as f32;
    let settles = match off.iter().rposition(|&off| off > STEADY) {
        None => frame(0),
        // The last is no way off itself.
        Some(at) => {
            let share = (off[at] - STEADY) / (off[at] - off[at + 1]);
            let [from, to] = [at, at + 1].map(|at| libm::logf(frame(at)));
            libm::expf(from + (to - from) * share)
        }
    };
    Ok(vec![
        ("shows", Some(frame(0) / RATE)),
        ("drift", Some(off[0])),
        ("settles", Some(settles / RATE)),
    ])
}

/// What moving costs a view's picture: how far it is from `held`, the same view held still, at its
/// `last` moving frame, and some frames `after` it stopped. All are as shown, and of `surfaces`.
///
/// Fails if a size isn't the view's, or `held` is black.
pub fn moved(
    surfaces: &Surfaces,
    held: &Image,
    last: &Image,
    after: &Image,
) -> Result<Named, String> {
    let light = |shown: &Image| Ok::<_, String>(Some(score(shown, held, surfaces)?.p90));
    Ok(vec![
        ("m.p90", light(last)?),
        ("m.flip", Some(flip::mean(held, last, surfaces)?)),
        ("m.detail", detail(surfaces, held, last)),
        ("h.p90", light(after)?),
        ("h.detail", detail(surfaces, held, after)),
    ])
}

/// `realtime`'s scores against the paths while something in the world always moves, `film` being the
/// frames after it.
///
/// Fails as [`score`] does.
pub fn live(
    surfaces: &Surfaces,
    realtime: &Image,
    traced: &Image,
    film: &[Blocks],
) -> Result<Named, String> {
    let patches = surfaces.patches(Kind::Smooth, realtime, traced)?;
    let flicker = surfaces.change(Kind::Smooth, film)?;
    Ok(vec![
        ("l.mean", Some(score(realtime, traced, surfaces)?.mean)),
        ("l.patches", patches.map(|[most, _]| most)),
        ("l.flicker", flicker.map(|change| change.mean)),
    ])
}

/// How much pixels of `shown` differ from those beside them, as a share of how much `held`'s do: 1
/// where it's as sharp, and less where it's soft. None if `held` is flat.
///
/// By the root of the mean square of what a pixel's brightness, as a display encodes it, has over the
/// mean of the four beside it. Both are of the view's size.
fn detail(surfaces: &Surfaces, held: &Image, shown: &Image) -> Option<f32> {
    let [held, shown] = [held, shown].map(|image| {
        let [width, height] = image.size.map(|side| side as usize);
        let bright: Vec<f32> = (image.pixels.iter())
            .map(|&light| linear_to_srgb(finite(light).dot(LUMA)))
            .collect();
        let inside = (1..height.saturating_sub(1))
            .flat_map(|y| (1..width.saturating_sub(1)).map(move |x| y * width + x));
        let squares = inside.filter(|&at| surfaces.draws(at)).map(|at| {
            let round = bright[at - 1] + bright[at + 1] + bright[at - width] + bright[at + width];
            let over = f64::from(bright[at] - round / 4.0);
            over * over
        });
        squares.sum::<f64>()
    });
    (held > 0.0).then(|| (shown / held).sqrt() as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [u32; 2] = [320, 240];

    fn picture(light: impl Fn(u32, u32) -> f32) -> Image {
        let pixels = (0..SIZE[0] * SIZE[1]).map(|at| [light(at % SIZE[0], at / SIZE[0]); 3]);
        Image {
            size: SIZE,
            pixels: pixels.collect(),
        }
    }

    /// Something drawn all over, tiled if `tiled`, under a sky of 80 rows.
    fn yard(tiled: bool) -> Surfaces {
        let drawn = |light: f32| move |_, y| if y < 80 { 0.0 } else { light };
        let color = picture(|x, y| {
            let light = if tiled && (x / 3 + y / 3).is_multiple_of(2) {
                0.2
            } else {
                0.8
            };
            drawn(light)(x, y)
        });
        let normal = picture(drawn(1.0));
        Surfaces::of(&color, &normal, &normal).expect("one size")
    }

    fn number(named: &Named, name: &str) -> f32 {
        let found = named.iter().find(|&&(of, _)| of == name);
        found.expect("a score").1.expect("a number")
    }

    /// Light 8% off as it shows at frame 60, 4% at 240 and none at 960 crosses 2% halfway, by the log
    /// of the frames, from 240 to 960: at 480, 8 seconds in. What's in the sky says nothing.
    #[test]
    fn light_settles_as_it_stays_near_its_end() {
        let of = |off: f32| Blocks::of(&picture(|_, y| if y < 80 { off } else { 1.0 + off }));
        let course = [(60, of(0.08)), (240, of(0.04)), (960, of(0.0))];
        let named = settling(&yard(false), &course).expect("comparable");
        assert_eq!(number(&named, "shows"), 1.0);
        assert!((number(&named, "drift") - 0.08).abs() < 0.005, "{named:?}");
        assert!((number(&named, "settles") - 8.0).abs() < 0.3, "{named:?}");

        // Light that was near its end, left and came back settles only then.
        let course = [(60, of(0.0)), (240, of(0.04)), (960, of(0.0))];
        let named = settling(&yard(false), &course).expect("comparable");
        assert!(number(&named, "settles") > 7.0, "{named:?}");
        // Light that never moves has settled as it shows.
        let named = settling(&yard(false), &course[2..]).expect("comparable");
        assert_eq!(number(&named, "settles"), 16.0);
        assert_eq!(number(&named, "drift"), 0.0);
    }

    /// A trail raises the light's error, a soft picture lowers the detail, and what the sky shows does
    /// neither.
    #[test]
    fn a_moving_view_is_held_to_itself_held_still() {
        let tiles = |x: u32, y: u32| match y {
            ..80 => 0.5,
            _ if (x / 3 + y / 3).is_multiple_of(2) => 0.2,
            _ => 0.6,
        };
        let surfaces = yard(true);
        let held = picture(tiles);
        let moved = |last: &Image| moved(&surfaces, &held, last, &held).expect("comparable");
        let same = moved(&held);
        assert_eq!(number(&same, "m.p90"), 0.0);
        assert_eq!(number(&same, "m.detail"), 1.0);

        let trail = moved(&picture(|x, y| {
            tiles(x, y) * if x < 80 && y >= 80 { 1.3 } else { 1.0 }
        }));
        assert!(number(&trail, "m.p90") > 0.2, "{trail:?}");
        assert!(number(&trail, "m.flip") > 0.0, "{trail:?}");
        assert_eq!(number(&trail, "h.p90"), 0.0);

        let soft = moved(&picture(|x, y| match y {
            ..80 => (x % 2) as f32,
            _ => 0.4 + 0.25 * (tiles(x, y) - 0.4),
        }));
        let detail = number(&soft, "m.detail");
        assert!((0.2..0.35).contains(&detail), "{detail}");
        assert!(number(&soft, "m.p90") < 0.05, "{soft:?}");
    }

    /// Light a tenth too bright in a world that moves has its error, and no more patches than flat
    /// light has.
    #[test]
    fn a_live_world_is_held_to_the_paths() {
        let surfaces = yard(false);
        let traced = picture(|_, _| 1.0);
        let light = picture(|_, _| 1.1);
        let film = [Blocks::of(&traced), Blocks::of(&light)];
        let named = live(&surfaces, &light, &traced, &film).expect("comparable");
        assert!(
            (number(&named, "l.mean") - 0.095).abs() < 0.002,
            "{named:?}"
        );
        assert!(number(&named, "l.patches") < 1e-4, "{named:?}");
        assert!(
            (number(&named, "l.flicker") - 0.095).abs() < 0.002,
            "{named:?}"
        );
    }
}
