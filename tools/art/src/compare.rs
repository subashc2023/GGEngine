//! `gg art compare`: pieces of art beside the ones they're made after, and how far off they are.
//!
//! A pair of one size is compared as it lies, pixel by pixel. Pictures of unlike sizes are first
//! placed over each other by their bounds, ours scaled to theirs, so shapes compare whatever their
//! resolution. A model is compared from each of eight sides, at one scale, turned the way that fits
//! best.

use std::path::{Path, PathBuf};

use serde::Serialize;

use gg_api::Failure;

use crate::canvas::{Canvas, GREY, LETTER, LIGHT, WIDTH};
use crate::pieces::{Alone, Piece, paired};
use crate::pixel::Picture;
use crate::view::apart;

/// The sides of a model, as [`Piece::sides`] has them.
pub const SIDES: [&str; 8] = [
    "front",
    "front right",
    "right",
    "back right",
    "back",
    "back left",
    "left",
    "front left",
];

/// What [`compare`] measured and drew.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Compared {
    /// The picture: theirs, ours and the difference of each pair.
    pub view: PathBuf,
    /// Its size in pixels.
    pub size: [u32; 2],
    /// The middle of the pairs' numbers.
    pub middle: Likeness,
    /// Each pair, the least alike first.
    pub pairs: Vec<Pair>,
    /// Pieces without a partner of their name.
    pub alone: Alone,
}

/// How alike two pictures are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Likeness {
    /// The share of the pixels either covers that are equal, for pixel art at one scale.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "maybe")]
    pub same: Option<f32>,
    /// What both shapes cover, over what either does.
    #[serde(serialize_with = "short")]
    pub outline: f32,
    /// The mean distance in OKLab where both cover: 0.02 is hardly seen, 0.1 is another shade.
    #[serde(serialize_with = "short")]
    pub color: f32,
}

/// Two pieces of one name, compared.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pair {
    pub name: String,
    #[serde(flatten)]
    pub like: Likeness,
    /// How many colors each uses.
    pub colors: Colors,
    /// How many times its size ours was drawn to match theirs by their bounds, if not as it lies.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "maybe")]
    pub scaled: Option<f32>,
    /// Where ours should move to match far better, in pixels, and the `same` it would have.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shift: Option<Shift>,
    /// The quarter turns, in degrees counterclockwise from above, that ours was turned to face as
    /// theirs does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turned: Option<u32>,
    /// Where they differ most.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worst: Option<Worst>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Colors {
    pub ours: usize,
    pub theirs: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Shift {
    pub right: i32,
    pub down: i32,
    #[serde(serialize_with = "short")]
    pub same: f32,
}

/// The part of a pair that differs most: the first and last rows and columns, in theirs' pixels from
/// 0, and how many of its pixels differ how.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Worst {
    /// The model's side it's seen from, with that side's own numbers.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    pub rows: [i32; 2],
    pub columns: [i32; 2],
    /// Pixels theirs covers and ours doesn't.
    pub lacking: u32,
    /// Pixels ours covers and theirs doesn't.
    pub extra: u32,
    /// Pixels both cover in colors that show a difference.
    pub recolored: u32,
    /// The two colors that are farthest apart in one pixel of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub farthest: Option<Farthest>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Side {
    pub side: &'static str,
    #[serde(flatten)]
    pub like: Likeness,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Farthest {
    pub row: i32,
    pub column: i32,
    pub ours: String,
    pub theirs: String,
}

pub(crate) fn short<S: serde::Serializer>(number: &f32, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_f64((f64::from(*number) * 1000.0).round() / 1000.0)
}

#[expect(
    clippy::ref_option,
    reason = "serde calls it with a reference to the field"
)]
fn maybe<S: serde::Serializer>(number: &Option<f32>, serializer: S) -> Result<S::Ok, S::Error> {
    match number {
        Some(number) => short(number, serializer),
        None => serializer.serialize_none(),
    }
}

/// A distance in OKLab that shows.
const SHOWS: f32 = 0.02;
/// What a pixel only one of the two covers counts as, as a distance in OKLab.
const UNCOVERED: f32 = 0.4;
/// The most pixels a side of a picture that may be pixel art.
const PIXEL_ART: u32 = 128;

pub(crate) fn covers(pixel: [u8; 4]) -> bool {
    pixel[3] >= 128
}

pub(crate) fn texel(picture: &Picture, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * picture.size[0] + x) * 4) as usize;
    let pixel = &picture.pixels[at..at + 4];
    [pixel[0], pixel[1], pixel[2], pixel[3]]
}

/// What `picture` covers: left, top, across and down, or `None` if it's clear.
pub(crate) fn bounds(picture: &Picture) -> Option<[u32; 4]> {
    let [wide, tall] = picture.size;
    let mut found: Option<[u32; 4]> = None;
    for y in 0..tall {
        for x in (0..wide).filter(|&x| covers(texel(picture, x, y))) {
            let [left, top, right, _] = found.unwrap_or([x, y, x, y]);
            found = Some([left.min(x), top, right.max(x), y]);
        }
    }
    found.map(|[left, top, right, bottom]| [left, top, right - left + 1, bottom - top + 1])
}

/// Whether `picture` is pixel art, by its size, its hard edges and its few colors.
pub(crate) fn is_pixel_art(picture: &Picture) -> bool {
    let texels = picture.pixels.as_chunks::<4>().0;
    picture.size.iter().all(|&side| side <= PIXEL_ART)
        && texels.iter().all(|pixel| matches!(pixel[3], 0 | 255))
        && crate::style::exact_colors(picture) <= 64
}

/// The side of a square as large as what `pictures` cover across and down at most.
fn extent(pictures: &[Picture]) -> f32 {
    let bounds = pictures.iter().filter_map(bounds);
    let [wide, tall] = bounds.fold([1, 1], |[wide, tall], [_, _, across, down]| {
        [wide.max(across), tall.max(down)]
    });
    ((wide * tall) as f32).sqrt()
}

/// How many times its size `ours` is drawn to match `theirs` by their bounds: by whole pixels, if
/// both are pixel art.
pub(crate) fn ratio(theirs: &Piece, ours: &Piece) -> f32 {
    let ratio = extent(&theirs.sides) / extent(&ours.sides);
    let pixel_art = |piece: &Piece| piece.sides.iter().all(is_pixel_art);
    // A small difference is shown, not scaled away.
    if !theirs.is_model() && (0.9..=1.1).contains(&ratio) {
        return 1.0;
    }
    if theirs.is_model() || !pixel_art(theirs) || !pixel_art(ours) {
        return ratio;
    }
    match ratio >= 1.0 {
        true => ratio.round(),
        false => 1.0 / (1.0 / ratio).round(),
    }
}

/// Two pictures laid over each other, on one grid of `theirs`' pixels.
pub(crate) struct Laid {
    pub theirs: Picture,
    pub ours: Picture,
    /// Where the grid starts, in theirs' pixels: before 0 where ours reaches past them.
    from: [i32; 2],
}

/// `ours` over `theirs`, `scale` times its size, their bounds' middles together. As they lie without
/// a scale, or if either is clear.
pub(crate) fn lay(theirs: &Picture, ours: &Picture, scale: Option<f32>) -> Laid {
    let (Some(scale), Some(their), Some(our)) = (scale, bounds(theirs), bounds(ours)) else {
        // Of one size, but for a clear one.
        let size = [0, 1].map(|axis| theirs.size[axis].max(ours.size[axis]));
        return Laid {
            theirs: moved(
                theirs,
                size,
                [0, 0],
                [0, 0, theirs.size[0], theirs.size[1]],
                1.0,
            ),
            ours: moved(ours, size, [0, 0], [0, 0, ours.size[0], ours.size[1]], 1.0),
            from: [0, 0],
        };
    };
    let sized = [2, 3].map(|axis| ((our[axis] as f32 * scale).round() as i32).max(1));
    let at = [0, 1].map(|axis| {
        let spare = their[axis + 2] as i32 - sized[axis];
        their[axis] as i32 + spare.div_euclid(2)
    });
    let from = at.map(|at| at.min(0));
    let size = [0, 1].map(|axis| {
        let past = (at[axis] + sized[axis]).max(theirs.size[axis] as i32);
        (past - from[axis]) as u32
    });
    let whole = [0, 0, theirs.size[0], theirs.size[1]];
    Laid {
        theirs: moved(theirs, size, from.map(|from| -from), whole, 1.0),
        ours: moved(
            ours,
            size,
            [0, 1].map(|axis| at[axis] - from[axis]),
            our,
            scale,
        ),
        from,
    }
}

/// A picture of `size` with `rect` of `picture` at `at`, `scale` times its size, each pixel the mean
/// of what it covers. So a whole number of times leaves pixels hard, and other scales stay smooth.
fn moved(picture: &Picture, size: [u32; 2], at: [i32; 2], rect: [u32; 4], scale: f32) -> Picture {
    let mut made = Picture {
        size,
        pixels: vec![0; (size[0] * size[1]) as usize * 4],
    };
    let sized = |side: u32| ((side as f32 * scale).round() as i32).max(1);
    // Samples a pixel, across and down, close enough together to miss none of the picture's.
    let samples = match scale == 1.0 {
        true => 1,
        false => ((2.0 / scale).ceil() as u32).max(4),
    };
    let source = |at: i32, sample: u32, most: u32| {
        let middle = (sample as f32 + 0.5) / samples as f32;
        (((at as f32 + middle) / scale) as u32).min(most - 1)
    };
    for y in 0..sized(rect[3]) {
        for x in 0..sized(rect[2]) {
            let (to_x, to_y) = (at[0] + x, at[1] + y);
            if to_x < 0 || to_y < 0 || to_x >= size[0] as i32 || to_y >= size[1] as i32 {
                continue;
            }
            let (mut sum, mut cover) = ([0u32; 3], 0);
            for down in 0..samples {
                let from_y = rect[1] + source(y, down, rect[3]);
                for right in 0..samples {
                    let from_x = rect[0] + source(x, right, rect[2]);
                    let [r, g, b, a] = texel(picture, from_x, from_y);
                    for (sum, channel) in sum.iter_mut().zip([r, g, b]) {
                        *sum += u32::from(channel) * u32::from(a);
                    }
                    cover += u32::from(a);
                }
            }
            if cover > 0 {
                let [r, g, b] = sum.map(|sum| (sum / cover) as u8);
                let to = ((to_y as u32 * size[0] + to_x as u32) * 4) as usize;
                let alpha = (cover / (samples * samples)) as u8;
                made.pixels[to..to + 4].copy_from_slice(&[r, g, b, alpha]);
            }
        }
    }
    made
}

/// How alike two pictures of one size are.
fn likeness(theirs: &Picture, ours: &Picture) -> Likeness {
    let (mut either, mut both, mut equal, mut sum) = (0u32, 0u32, 0u32, 0.0);
    let texels = theirs.pixels.as_chunks::<4>().0;
    for (&their, &our) in texels.iter().zip(ours.pixels.as_chunks::<4>().0) {
        match (covers(their), covers(our)) {
            (false, false) => continue,
            (true, true) => {
                both += 1;
                if their[..3] == our[..3] {
                    equal += 1;
                } else {
                    sum += apart([their[0], their[1], their[2]], [our[0], our[1], our[2]]);
                }
            }
            _ => {}
        }
        either += 1;
    }
    let share = |part: u32| match either {
        // Two clear pictures are alike.
        0 => 1.0,
        either => part as f32 / either as f32,
    };
    Likeness {
        same: Some(share(equal)),
        outline: share(both),
        color: sum / both.max(1) as f32,
    }
}

/// The way within 2 pixels that ours, moved, matches theirs far better.
fn shift(laid: &Laid, same: f32) -> Option<Shift> {
    /// How much better a shift must match to be worth saying.
    const FAR: f32 = 0.1;
    let size = laid.ours.size;
    let whole = [0, 0, size[0], size[1]];
    let shifts = (-2..=2).flat_map(|down| (-2..=2).map(move |right| [right, down]));
    let tried = shifts.map(|at| {
        let ours = moved(&laid.ours, size, at, whole, 1.0);
        let same = likeness(&laid.theirs, &ours).same.unwrap_or(0.0);
        Shift {
            right: at[0],
            down: at[1],
            same,
        }
    });
    tried
        .max_by(|a, b| a.same.total_cmp(&b.same))
        .filter(|best| best.same > same + FAR)
}

/// The square of a quarter of the pictures' side where they differ most, or `None` if none shows.
fn worst(laid: &Laid) -> Option<Worst> {
    let [wide, tall] = laid.theirs.size;
    let side = (wide.max(tall) / 4).max(2);
    let differs = |x: u32, y: u32| {
        let (their, our) = (texel(&laid.theirs, x, y), texel(&laid.ours, x, y));
        match (covers(their), covers(our)) {
            (false, false) => 0.0,
            (true, true) if their[..3] == our[..3] => 0.0,
            (true, true) => apart([their[0], their[1], their[2]], [our[0], our[1], our[2]]),
            _ => UNCOVERED,
        }
    };
    // Each entry sums what's above and left of it, so any square's sum takes four.
    let across = wide as usize + 1;
    let mut sums = vec![0.0f64; across * (tall as usize + 1)];
    for y in 0..tall as usize {
        let mut row = 0.0;
        for x in 0..wide as usize {
            row += f64::from(differs(x as u32, y as u32));
            sums[(y + 1) * across + x + 1] = sums[y * across + x + 1] + row;
        }
    }
    let sum = |x: usize, y: usize| {
        let (right, below) = (
            (x + side as usize).min(wide as usize),
            (y + side as usize).min(tall as usize),
        );
        sums[below * across + right] - sums[y * across + right] - sums[below * across + x]
            + sums[y * across + x]
    };
    let lefts = 0..=wide.saturating_sub(side) as usize;
    let tops = 0..=tall.saturating_sub(side) as usize;
    let squares = tops.flat_map(|y| lefts.clone().map(move |x| (x, y)));
    let (x, y) = squares
        .max_by(|&a, &b| sum(a.0, a.1).total_cmp(&sum(b.0, b.1)))
        .filter(|&(x, y)| sum(x, y) > f64::from(SHOWS))?;
    let (left, top) = (x as u32, y as u32);
    let (right, below) = ((left + side).min(wide), (top + side).min(tall));
    let (mut lacking, mut extra, mut recolored) = (0, 0, 0);
    let mut farthest: Option<(f32, u32, u32)> = None;
    for (x, y) in (top..below).flat_map(|y| (left..right).map(move |x| (x, y))) {
        let covered = [&laid.theirs, &laid.ours].map(|picture| covers(texel(picture, x, y)));
        let far = differs(x, y);
        match covered {
            [true, false] => lacking += 1,
            [false, true] => extra += 1,
            _ if far > SHOWS => {
                recolored += 1;
                if farthest.is_none_or(|(most, ..)| far > most) {
                    farthest = Some((far, x, y));
                }
            }
            _ => {}
        }
    }
    let place = |x: u32, y: u32| [x as i32 + laid.from[0], y as i32 + laid.from[1]];
    let ([first, above], [last, under]) = (place(left, top), place(right - 1, below - 1));
    let hex = |picture: &Picture, x: u32, y: u32| {
        let [r, g, b, _] = texel(picture, x, y);
        format!("#{r:02x}{g:02x}{b:02x}")
    };
    Some(Worst {
        side: None,
        rows: [above, under],
        columns: [first, last],
        lacking,
        extra,
        recolored,
        farthest: farthest.map(|(_, x, y)| {
            let [column, row] = place(x, y);
            Farthest {
                row,
                column,
                ours: hex(&laid.ours, x, y),
                theirs: hex(&laid.theirs, x, y),
            }
        }),
    })
}

/// A pair, and its pictures: each side's name, and the two laid over each other.
type Shown = (Pair, Vec<(&'static str, Laid)>);

/// Compares two pictures.
fn pictures(theirs: &Piece, ours: &Piece) -> Shown {
    let (name, scale) = (theirs.name(), ratio(theirs, ours));
    let (theirs, ours) = (&theirs.sides[0], &ours.sides[0]);
    let scale = (theirs.size != ours.size).then_some(scale);
    let laid = lay(theirs, ours, scale);
    let crisp =
        is_pixel_art(theirs) && is_pixel_art(ours) && scale.is_none_or(|scale| scale == 1.0);
    let mut like = likeness(&laid.theirs, &laid.ours);
    let mut shifted = None;
    if crisp {
        shifted = like.same.and_then(|same| shift(&laid, same));
    } else {
        like.same = None;
    }
    let pair = Pair {
        name: name.to_owned(),
        like,
        colors: Colors {
            ours: crate::style::count_colors(ours),
            theirs: crate::style::count_colors(theirs),
        },
        scaled: scale.filter(|&scale| scale != 1.0),
        shift: shifted,
        turned: None,
        worst: worst(&laid),
    };
    (pair, vec![("", laid)])
}

/// Compares two models by their sides, ours turned the quarter turn that fits best.
fn models(theirs: &Piece, ours: &Piece, scale: f32) -> Shown {
    let (their_sides, our_sides) = (&theirs.sides, &ours.sides);
    let count = their_sides.len().min(our_sides.len());
    let turned = |quarters: usize| {
        let laid = (0..count).map(|side| {
            let our = &our_sides[(side + quarters * count / 4) % count];
            lay(&their_sides[side], our, Some(scale))
        });
        let laid: Vec<Laid> = laid.collect();
        let likes: Vec<Likeness> = (laid.iter())
            .map(|laid| Likeness {
                same: None,
                ..likeness(&laid.theirs, &laid.ours)
            })
            .collect();
        (mean(&likes), likes, laid)
    };
    let mut best = (0, turned(0));
    for quarters in 1..4 {
        let tried = turned(quarters);
        // A shape alike from every side stays as it's made.
        if apartness(tried.0) + 0.01 < apartness(best.1.0) {
            best = (quarters, tried);
        }
    }
    let (quarters, (like, likes, laid)) = best;
    let far = (0..count).max_by(|&a, &b| apartness(likes[a]).total_cmp(&apartness(likes[b])));
    let worst = far.and_then(|side| {
        Some(Worst {
            side: Some(Side {
                side: SIDES[side % SIDES.len()],
                like: likes[side],
            }),
            ..worst(&laid[side])?
        })
    });
    let colors = |piece: &Piece| {
        let counts = piece.sides.iter().map(crate::style::count_colors);
        counts.max().unwrap_or(0)
    };
    let pair = Pair {
        name: theirs.name().to_owned(),
        like,
        colors: Colors {
            ours: colors(ours),
            theirs: colors(theirs),
        },
        scaled: (scale != 1.0).then_some(scale),
        shift: None,
        turned: (quarters > 0).then_some(quarters as u32 * 90),
        worst,
    };
    (pair, SIDES.into_iter().zip(laid).collect())
}

/// `ours` laid over `theirs`, as [`compare`] does, seen from the front's right if they're models.
pub(crate) fn beside(theirs: &Piece, ours: &Piece) -> Laid {
    // Scaling softens a picture a little, which would tell ours from theirs.
    let scale = match ratio(theirs, ours) {
        near if (0.95..=1.05).contains(&near) => 1.0,
        far => far,
    };
    let (_, mut laid) = match theirs.is_model() {
        true => models(theirs, ours, scale),
        false => pictures(theirs, ours),
    };
    let at = usize::from(laid.len() > 1);
    laid.swap_remove(at).1
}

/// One number for how unlike two pictures are, to order them by.
fn apartness(like: Likeness) -> f32 {
    let whole = 1.0 - like.outline + 2.0 * like.color;
    like.same.map_or(whole, |same| whole + 1.0 - same)
}

fn mean(likes: &[Likeness]) -> Likeness {
    let count = likes.len().max(1) as f32;
    Likeness {
        same: None,
        outline: likes.iter().map(|like| like.outline).sum::<f32>() / count,
        color: likes.iter().map(|like| like.color).sum::<f32>() / count,
    }
}

/// The middle of `numbers`, or 0 of none.
pub(crate) fn middle(numbers: impl Iterator<Item = f32>) -> f32 {
    let mut numbers: Vec<f32> = numbers.collect();
    numbers.sort_by(f32::total_cmp);
    match (numbers.len(), numbers.len() / 2) {
        (0, _) => 0.0,
        (count, half) if count % 2 == 1 => numbers[half],
        (_, half) => (numbers[half - 1] + numbers[half]) / 2.0,
    }
}

/// Compares each of `ours` with its partner in `theirs`, and draws the pairs into a PNG at `out`.
///
/// # Errors
///
/// - `compare.none` or `compare.kind`: as [`paired`].
/// - `view.bad` or `pixel.write`: the picture can't be written.
pub fn compare(ours: &[Piece], theirs: &[Piece], out: &Path) -> Result<Compared, Failure> {
    let (pairs, alone) = paired(ours, theirs)?;
    let mut shown: Vec<Shown> = (pairs.into_iter())
        .map(|(their, our)| match their.is_model() {
            true => models(their, our, ratio(their, our)),
            false => pictures(their, our),
        })
        .collect();
    shown.sort_by(|a, b| apartness(b.0.like).total_cmp(&apartness(a.0.like)));
    let size = draw(&shown, out)?;
    let pairs: Vec<Pair> = shown.into_iter().map(|(pair, _)| pair).collect();
    let sames: Vec<f32> = pairs.iter().filter_map(|pair| pair.like.same).collect();
    Ok(Compared {
        view: out.to_path_buf(),
        size,
        middle: Likeness {
            same: (!sames.is_empty()).then(|| middle(sames.into_iter())),
            outline: middle(pairs.iter().map(|pair| pair.like.outline)),
            color: middle(pairs.iter().map(|pair| pair.like.color)),
        },
        pairs,
        alone,
    })
}

/// Clear pixels between the pictures of a comparison.
const GAP: u32 = 8;
/// The ground a difference is drawn on, which no shade of grey, red or blue is.
const GROUND: [u8; 3] = [52, 84, 64];
const LACKING: [u8; 3] = [232, 48, 40];
const EXTRA: [u8; 3] = [56, 104, 255];

/// The side of the square each picture is shown in, `most` at most: `largest`, the largest one's own,
/// as many whole times as the canvas stays short enough to read, `high(side)` pixels.
pub(crate) fn tile(largest: u32, most: u32, high: impl Fn(u32) -> u32) -> u32 {
    let whole = (1..=most / largest).rev().find(|&times| {
        // Twice its size is worth a longer picture.
        let tallest = if times > 2 { 1500 } else { 2200 };
        high(times * largest) <= tallest
    });
    match whole {
        Some(times) => times * largest,
        None => (48..=most.min(largest))
            .rev()
            .find(|&side| high(side) <= 2200)
            .unwrap_or(48),
    }
}

/// Draws each pair's pictures and difference, enlarged as far as they all fit, several pairs to a row
/// where there's room. Returns the picture's size.
fn draw(shown: &[Shown], out: &Path) -> Result<[u32; 2], Failure> {
    /// Rows above each pair for its name.
    const NAME: u32 = 20;
    // Two models show every side. More show two sides each: one from the front's right, and the
    // worst.
    let few = shown.len() <= 2;
    let mut cells: Vec<(String, String, &Laid)> = Vec::new();
    for (pair, sides) in shown {
        let worst = pair.worst.as_ref().and_then(|worst| worst.side);
        let worst = worst.map(|side| side.side);
        for (side, laid) in sides {
            if !few && !side.is_empty() && *side != SIDES[1] && Some(*side) != worst {
                continue;
            }
            let like = match side.is_empty() {
                true => pair.like,
                false => Likeness {
                    same: None,
                    ..likeness(&laid.theirs, &laid.ours)
                },
            };
            let numbers = match like.same {
                Some(same) => format!("same {same:.2}"),
                None => format!("outline {:.2} color {:.2}", like.outline, like.color),
            };
            let name = [pair.name.as_str(), side].join(" ");
            cells.push((name.trim_end().to_owned(), numbers, laid));
        }
    }
    let sides = cells.iter().map(|(.., laid)| laid.theirs.size);
    let largest = sides.flatten().max().unwrap_or(1).max(1);
    let count = cells.len() as u32;
    let sized = |side: u32| {
        let across = ((WIDTH - GAP) / (3 * (side + GAP) + GAP)).max(1);
        (across, count.div_ceil(across) * (side + NAME + GAP) + GAP)
    };
    let side = tile(largest, 480, |side| sized(side).1);
    let (across, high) = sized(side);
    let mut canvas = Canvas::default();
    let title = canvas.band(String::new(), 24, [40, 40, 44]);
    canvas.words("theirs, ours, difference:", [GAP, title + 5], 2, LIGHT);
    let mut left = GAP + 26 * LETTER * 2;
    for (words, color) in [
        ("ours lacks", LACKING),
        ("ours adds", EXTRA),
        ("another color, whiter if farther", [200; 3]),
    ] {
        left += canvas.words(words, [left, title + 5], 2, color) + 2 * LETTER * 2;
    }
    let top = canvas.band(String::new(), high, [78, 77, 82]);
    for (at, (name, numbers, laid)) in (0u32..).zip(&cells) {
        let left = GAP + at % across * (3 * (side + GAP) + GAP);
        let top = top + GAP + at / across * (side + NAME + GAP);
        let room = (3 * (side + GAP) / LETTER) as usize;
        let title = format!("{name}  {numbers}");
        let size = if title.len() * 2 <= room { 2 } else { 1 };
        canvas.words(
            &title,
            [left, top + if size == 2 { 1 } else { 6 }],
            size,
            LIGHT,
        );
        let [wide, tall] = laid.theirs.size;
        let most = wide.max(tall).max(1);
        let scale = match side >= most {
            true => (side / most) as f32,
            false => side as f32 / most as f32,
        };
        let difference = difference(laid);
        let grounds = [
            (&laid.theirs, GREY),
            (&laid.ours, GREY),
            (&difference, GROUND),
        ];
        for (place, (picture, ground)) in (0u32..).zip(grounds) {
            let at = [left + place * (side + GAP), top + NAME];
            let sized = [wide, tall].map(|side| (side as f32 * scale).ceil() as u32);
            canvas.fill([at[0], at[1], sized[0], sized[1]], ground);
            canvas.draw(picture, [0, 0, wide, tall], at, scale);
        }
    }
    canvas.write(out)
}

/// Where the two differ: red where ours lacks, blue where it adds, and a shade of grey for how far
/// their colors are apart.
fn difference(laid: &Laid) -> Picture {
    let texels = laid.theirs.pixels.as_chunks::<4>().0;
    let ours = laid.ours.pixels.as_chunks::<4>().0;
    let pixels = texels.iter().zip(ours).flat_map(|(&their, &our)| {
        let [r, g, b] = match (covers(their), covers(our)) {
            (false, false) => return [0; 4],
            (true, false) => LACKING,
            (false, true) => EXTRA,
            (true, true) => {
                let far = apart([their[0], their[1], their[2]], [our[0], our[1], our[2]]);
                // By its root, so that a small difference shows.
                [((far / 0.5).min(1.0).sqrt() * 255.0) as u8; 3]
            }
        };
        [r, g, b, 255]
    });
    Picture {
        size: laid.theirs.size,
        pixels: pixels.collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture of `rows`: `#` red, `o` blue, else clear.
    fn picture(rows: &[&str]) -> Picture {
        let pixels = rows.iter().flat_map(|row| row.bytes());
        Picture {
            size: [rows[0].len() as u32, rows.len() as u32],
            pixels: pixels
                .flat_map(|letter| match letter {
                    b'#' => [200, 40, 40, 255],
                    b'o' => [40, 40, 200, 255],
                    _ => [0; 4],
                })
                .collect(),
        }
    }

    fn piece(sides: Vec<Picture>) -> Piece {
        Piece {
            names: vec!["it".to_owned()],
            sides,
        }
    }

    #[test]
    fn a_pair_of_one_size_is_compared_as_it_lies() {
        let theirs = piece(vec![picture(&["....", ".##.", ".##.", "...."])]);
        let ours = piece(vec![picture(&["....", ".oo.", ".##.", "...#"])]);
        let (pair, _) = pictures(&theirs, &ours);
        // Of 5 pixels either covers, both cover 4, and 2 of those are equal.
        assert_eq!((pair.like.outline, pair.like.same), (0.8, Some(0.4)));
        let far = apart([200, 40, 40], [40, 40, 200]);
        assert_eq!(pair.like.color, far / 2.0);
        assert_eq!((pair.colors.ours, pair.colors.theirs), (2, 1));
        assert_eq!((pair.scaled, pair.shift), (None, None));
        let worst = pair.worst.expect("they differ");
        let farthest = worst.farthest.expect("a color differs");
        assert_eq!((farthest.row, farthest.column), (1, 1));
        assert_eq!((worst.recolored, worst.lacking, worst.extra), (2, 0, 0));
    }

    /// One drawn twice the size, or a pixel off, is told so.
    #[test]
    fn a_pair_is_scaled_and_shifted() {
        let theirs = piece(vec![picture(&["......", ".#o#..", ".###..", "......"])]);
        let twice = [
            "........", "##oo##..", "##oo##..", "######..", "######..", "........",
        ];
        let (pair, _) = pictures(&theirs, &piece(vec![picture(&twice)]));
        assert_eq!((pair.scaled, pair.like.outline), (Some(0.5), 1.0));
        assert_eq!((pair.like.color, pair.worst), (0.0, None));
        let off = piece(vec![picture(&["......", "..#o#.", "..###.", "......"])]);
        let (pair, _) = pictures(&theirs, &off);
        let shift = pair.shift.expect("a pixel off");
        assert_eq!((shift.right, shift.down, shift.same), (-1, 0, 1.0));
    }

    /// A model that faces another way is turned to match.
    #[test]
    fn a_model_is_turned_to_match() {
        // A mast on one side, seen from each quarter and between.
        let mast = |column: usize| {
            let mut rows = [[b'.'; 8]; 8];
            rows[6] = *b"########";
            rows[7] = *b"########";
            for row in &mut rows[..6] {
                row[column] = b'o';
            }
            let rows = rows.map(|row| String::from_utf8(row.to_vec()).expect("letters"));
            picture(&rows.each_ref().map(String::as_str))
        };
        let around = [0, 1, 3, 5, 7, 6, 4, 2].map(mast);
        let mut turned = around.clone();
        turned.rotate_left(2);
        let (pair, sides) = models(&piece(around.to_vec()), &piece(turned.to_vec()), 1.0);
        assert_eq!((pair.turned, pair.like.outline), (Some(270), 1.0));
        assert_eq!(sides.len(), 8);
    }
}
