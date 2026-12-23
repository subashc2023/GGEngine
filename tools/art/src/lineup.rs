//! `gg art lineup`: whether a judge can tell ours from theirs.
//!
//! Pairs of one name stand side by side as A and B, whose is which by chance and not said. The key
//! goes in a file of its own, and [`mark`] marks a judge's answers by it.

use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use gg_api::Failure;

use crate::canvas::{Canvas, GREY, LIGHT, WIDTH};
use crate::codes;
use crate::compare::{Laid, beside, tile};
use crate::pieces::{Alone, Piece, paired};

/// A lineup drawn.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lined {
    pub view: PathBuf,
    /// Its size in pixels.
    pub size: [u32; 2],
    /// How many pairs it shows, numbered from 1.
    pub pairs: usize,
    /// The file that says whose is which. A judge must not read it.
    pub key: PathBuf,
    pub alone: Alone,
}

/// What a key's file holds.
#[derive(Serialize, Deserialize)]
struct Key {
    /// Each pair's letter that's ours, and its name, by number.
    pairs: Vec<(char, String)>,
}

/// A judge's answers, marked.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Marked {
    /// How many of ours were told from theirs.
    pub found: usize,
    /// How many pairs were answered.
    pub of: usize,
    /// How many pairs of the lineup have no answer.
    pub unanswered: usize,
    /// The odds that a judge who can't tell finds as many or more: near 0, ours stand out.
    #[serde(serialize_with = "crate::compare::short")]
    pub by_chance: f32,
    /// The pieces found, and those taken for theirs.
    pub told: Vec<String>,
    pub passed: Vec<String>,
}

/// Draws each of `ours` beside its partner in `theirs` into a PNG at `out`, in an order from `seed`,
/// or from chance, and writes the key to `out` with `.key` after it.
///
/// # Errors
///
/// - `compare.none` or `compare.kind`: as [`paired`].
/// - `view.bad`, `pixel.write` or `lineup.key`: a file can't be written.
pub fn lineup(
    ours: &[Piece],
    theirs: &[Piece],
    seed: Option<u64>,
    out: &Path,
) -> Result<Lined, Failure> {
    let (mut pairs, alone) = paired(ours, theirs)?;
    let mut chance = Chance(seed.unwrap_or_else(|| RandomState::new().build_hasher().finish()));
    for last in (1..pairs.len()).rev() {
        pairs.swap(last, chance.below(last as u64 + 1) as usize);
    }
    let shown = pairs.iter().map(|(their, our)| {
        let letter = if chance.below(2) == 0 { 'A' } else { 'B' };
        (beside(their, our), letter, their.name().to_owned())
    });
    let shown: Vec<(Laid, char, String)> = shown.collect();
    let size = draw(&shown, out)?;
    let key = out.with_added_extension("key");
    let pairs = shown.into_iter().map(|(_, letter, name)| (letter, name));
    let held = Key {
        pairs: pairs.collect(),
    };
    let text = serde_json::to_string(&held).expect("a key serializes");
    std::fs::write(&key, text).map_err(|error| {
        let message = format!("{}: can't be written: {error}", key.display());
        Failure::new(codes::LINEUP_KEY, message)
    })?;
    Ok(Lined {
        view: out.to_path_buf(),
        size,
        pairs: held.pairs.len(),
        key,
        alone,
    })
}

/// Marks `answers`, each a pair's number and the letter taken for ours, by the key at `key`.
///
/// # Errors
///
/// - `lineup.key`: the key doesn't read, there are no answers, or one isn't `1A`'s like, names no
///   pair of the lineup, or answers a pair twice.
pub fn mark(key: &Path, answers: &[String]) -> Result<Marked, Failure> {
    let bad = |message: String| Failure::new(codes::LINEUP_KEY, message);
    let text = std::fs::read_to_string(key)
        .map_err(|error| bad(format!("can't read {}: {error}", key.display())))?;
    let key: Key = serde_json::from_str(&text)
        .map_err(|error| bad(format!("{} isn't a lineup's key: {error}", key.display())))?;
    if answers.is_empty() {
        return Err(bad("give the judge's answers, as `1A,2B`".to_owned()));
    }
    let mut given: Vec<Option<char>> = vec![None; key.pairs.len()];
    for answer in answers {
        let letter = answer.chars().last().map(|last| last.to_ascii_uppercase());
        let letter = letter.filter(|letter| matches!(letter, 'A' | 'B'));
        let number = answer.get(..answer.len().saturating_sub(1));
        let number = number.and_then(|number| number.parse::<usize>().ok());
        let (Some(letter), Some(number)) = (letter, number) else {
            return Err(bad(format!(
                "an answer is a pair's number and A or B, as `3A`, not `{answer}`"
            )));
        };
        let count = given.len();
        let place = number.checked_sub(1).and_then(|at| given.get_mut(at));
        let place =
            place.ok_or_else(|| bad(format!("the lineup has pairs 1 to {count}, not {number}")))?;
        if place.replace(letter).is_some() {
            return Err(bad(format!("pair {number} is answered twice")));
        }
    }
    let (mut told, mut passed) = (Vec::new(), Vec::new());
    for ((ours, name), letter) in key.pairs.into_iter().zip(&given) {
        match letter {
            Some(letter) if *letter == ours => told.push(name),
            Some(_) => passed.push(name),
            None => {}
        }
    }
    let of = told.len() + passed.len();
    Ok(Marked {
        found: told.len(),
        of,
        unanswered: given.len() - of,
        by_chance: by_chance(told.len(), of),
        told,
        passed,
    })
}

/// The odds of `found` heads or more in `of` tosses of a coin.
fn by_chance(found: usize, of: usize) -> f32 {
    let mut odds = libm::pow(0.5, of as f64);
    let mut sum = 0.0;
    for heads in 0..=of {
        if heads >= found {
            sum += odds;
        }
        odds *= (of - heads) as f64 / (heads + 1) as f64;
    }
    sum.min(1.0) as f32
}

/// Numbers from a seed, by SplitMix64 (Steele, Lea and Flood, 2014).
pub(crate) struct Chance(pub u64);

impl Chance {
    /// One from 0 up to `most`, `most` left out.
    pub(crate) fn below(&mut self, most: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) % most
    }
}

/// Clear pixels between pictures.
const GAP: u32 = 10;
const BEHIND: [u8; 3] = [78, 77, 82];

/// Draws the pairs, each as large as all fit, ours at the letter each has.
fn draw(shown: &[(Laid, char, String)], out: &Path) -> Result<[u32; 2], Failure> {
    /// Rows above each pair for its number and letters.
    const NAME: u32 = 22;
    let count = shown.len() as u32;
    let sized = |side: u32| {
        let across = ((WIDTH - GAP) / (2 * side + 4 * GAP)).max(1);
        (
            across,
            count.div_ceil(across) * (side + NAME + 2 * GAP) + GAP,
        )
    };
    let sides = shown.iter().map(|(laid, ..)| laid.theirs.size);
    let largest = sides.flatten().max().unwrap_or(1).max(1);
    let side = tile(largest, 512, |side| sized(side).1);
    let (across, high) = sized(side);
    let mut canvas = Canvas::default();
    let top = canvas.band(String::new(), high, BEHIND);
    for (at, (laid, letter, _)) in (0u32..).zip(shown) {
        let left = GAP + at % across * (2 * side + 4 * GAP);
        let top = top + GAP + at / across * (side + NAME + 2 * GAP);
        let pair = match letter {
            'A' => [&laid.ours, &laid.theirs],
            _ => [&laid.theirs, &laid.ours],
        };
        let [wide, tall] = laid.theirs.size;
        let most = wide.max(tall).max(1);
        let scale = match side >= most {
            true => (side / most) as f32,
            false => side as f32 / most as f32,
        };
        for (place, (picture, letter)) in (0u32..).zip(pair.into_iter().zip(["A", "B"])) {
            let left = left + place * (side + GAP);
            canvas.words(&format!("{}{letter}", at + 1), [left, top], 2, LIGHT);
            let sized = [wide, tall].map(|side| (side as f32 * scale).ceil() as u32);
            canvas.fill([left, top + NAME, sized[0], sized[1]], GREY);
            canvas.draw(picture, [0, 0, wide, tall], [left, top + NAME], scale);
        }
    }
    canvas.write(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::Picture;

    /// A judge's answers are marked by the key, whose is which is by chance, and a judge who's right
    /// every time is hardly lucky.
    #[test]
    fn answers_are_marked_by_the_key() {
        let piece = |name: usize, shade: u8| Piece {
            names: vec![format!("p{name}")],
            sides: vec![Picture {
                size: [4, 4],
                pixels: [shade, shade, shade, 255].repeat(16),
            }],
        };
        let set = |shade: u8| (0..8).map(|name| piece(name, shade)).collect::<Vec<_>>();
        let out = std::env::temp_dir().join(format!("gg-lineup-{}.png", std::process::id()));
        let lined = lineup(&set(200), &set(40), Some(7), &out).expect("a lineup");
        let key: Key = serde_json::from_str(&std::fs::read_to_string(&lined.key).expect("a key"))
            .expect("reads");
        let letters: Vec<char> = key.pairs.iter().map(|(letter, _)| *letter).collect();
        assert!(
            letters.contains(&'A') && letters.contains(&'B'),
            "{letters:?}"
        );
        let right = (1..)
            .zip(&letters)
            .map(|(at, letter)| format!("{at}{letter}"));
        let right: Vec<String> = right.collect();
        let marked = mark(&lined.key, &right).expect("marked");
        assert_eq!((marked.found, marked.of, marked.unanswered), (8, 8, 0));
        assert_eq!(marked.by_chance, 1.0 / 256.0);
        let one = match letters[0] {
            'A' => "1b",
            _ => "1a",
        };
        let marked = mark(&lined.key, &[one.to_owned()]).expect("marked");
        assert_eq!((marked.found, marked.of, marked.unanswered), (0, 1, 7));
        assert_eq!((marked.by_chance, marked.passed.len()), (1.0, 1));
        for wrong in [&["9A"][..], &["1C"], &["A"], &["1A", "1B"], &[]] {
            let answers: Vec<String> = wrong.iter().map(|&answer| answer.to_owned()).collect();
            let refused = mark(&lined.key, &answers).expect_err("refused");
            assert_eq!(refused.code, codes::LINEUP_KEY.as_str(), "{wrong:?}");
        }
        assert_eq!(by_chance(2, 3), 0.5);
    }
}
