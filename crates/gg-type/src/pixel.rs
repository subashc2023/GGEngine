//! Pixel fonts: a `.font` file's rows of pixels.
//!
//! ```ron
//! (
//!     // Rows of pixels over the baseline, and under it.
//!     ascent: 5, descent: 1,
//!     // Clear rows over each line, and clear columns after each letter.
//!     gap: 1, spacing: 1,
//!     // Clear columns of a space, before its spacing.
//!     space: 2,
//!     // Whether small letters draw as capitals. Left out, they don't.
//!     capitals: true,
//!     glyphs: [
//!         // The letters side by side, a space apart: `#` is a pixel, `.` is clear. Rows go down
//!         // from the top, and those left out at the bottom are clear.
//!         (letters: "Hi,", rows: [
//!             "#.# # ..",
//!             "#.# . ..",
//!             "### # ..",
//!             "#.# # ..",
//!             "#.# # .#",
//!             "... . #.",
//!         ]),
//!     ],
//! )
//! ```
//!
//! An em is a line, `gap + ascent + descent` rows. So text whose `size` is that many pixels draws
//! each of the font's at one, and twice that draws each at two. Its edges are sharp where they
//! fall between the screen's pixels, as they do at a whole scale from a whole pixel.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::{Letter, Point, Typeface};

/// Font units a pixel.
const UNIT: i32 = 64;

/// The most pixels a letter is across, and a line down.
const MOST_SIDE: u32 = 64;

/// The most letters a font draws.
const MOST_LETTERS: usize = 4096;

/// A `.font` file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Drawn {
    ascent: u32,
    descent: u32,
    gap: u32,
    spacing: u32,
    space: u32,
    /// Whether small letters draw as capitals.
    #[serde(default)]
    capitals: bool,
    glyphs: Vec<Band>,
}

/// Letters drawn side by side.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Band {
    letters: String,
    rows: Vec<String>,
}

/// A place in pixels, across from the letter's start and up from the baseline.
type At = (i32, i32);

/// A letter's width and pixels.
#[derive(Clone, Debug, Default, PartialEq)]
struct Pixels {
    width: u32,
    filled: BTreeSet<At>,
}

/// The font that the file `text` draws.
pub(crate) fn read(text: &str) -> Result<Typeface, String> {
    let drawn: Drawn = crate::parsed(text)?;
    let line = [drawn.ascent, drawn.descent, drawn.gap]
        .into_iter()
        .try_fold(0_u32, u32::checked_add);
    if drawn.ascent == 0 || line.is_none_or(|line| line > MOST_SIDE) {
        return Err(format!(
            "has lines of `ascent`, `descent` and `gap` that aren't 1 to {MOST_SIDE} rows together"
        ));
    }
    if drawn.spacing > MOST_SIDE || drawn.space > MOST_SIDE {
        return Err(format!(
            "has a `spacing` or `space` over {MOST_SIDE} columns"
        ));
    }
    let space = Pixels {
        width: drawn.space,
        ..Pixels::default()
    };
    let mut letters = BTreeMap::from([(' ', space)]);
    for band in &drawn.glyphs {
        for (letter, shape) in band.read(&drawn)? {
            if letters.insert(letter, shape).is_some() {
                return Err(format!("draws {letter:?} twice"));
            }
        }
    }
    if drawn.capitals {
        for capital in 'A'..='Z' {
            if let Some(shape) = letters.get(&capital).cloned() {
                letters.entry(capital.to_ascii_lowercase()).or_insert(shape);
            }
        }
    }
    if letters.len() > MOST_LETTERS {
        return Err(format!("draws over {MOST_LETTERS} letters"));
    }
    let letters = letters.into_iter().map(|(letter, pixels)| {
        let point = |&(x, y): &At| Point {
            x: x * UNIT,
            y: y * UNIT,
            on: true,
        };
        let outlines = outlines(&pixels.filled);
        let outlines = outlines
            .iter()
            .map(|corners| corners.iter().map(point).collect());
        let shape = Letter {
            advance: (pixels.width + drawn.spacing) as i32 * UNIT,
            outlines: outlines.collect(),
        };
        (letter, shape)
    });
    Ok(Typeface {
        units: (drawn.gap + drawn.ascent + drawn.descent) as i32 * UNIT,
        // The gap is part of what's over the baseline, so that a line's middle is between two
        // pixels where a line has an even number of rows.
        ascent: (drawn.ascent + drawn.gap) as i32 * UNIT,
        descent: -(drawn.descent as i32) * UNIT,
        weight: 400,
        letters: letters.collect(),
        kerning: BTreeMap::new(),
    })
}

impl Band {
    /// Its letters' shapes, on `font`'s lines.
    fn read(&self, font: &Drawn) -> Result<Vec<(char, Pixels)>, String> {
        let letters: Vec<char> = self.letters.chars().collect();
        let named = format!("`letters: {:?}`", self.letters);
        let most = font.ascent + font.descent;
        if self.rows.is_empty() || self.rows.len() > most as usize {
            let rows = self.rows.len();
            return Err(format!(
                "has {named} drawn in {rows} rows, not 1 to {most}, its `ascent` and `descent`"
            ));
        }
        let mut shapes: Vec<Pixels> = letters.iter().map(|_| Pixels::default()).collect();
        for (down, row) in self.rows.iter().enumerate() {
            let parts: Vec<&str> = row.split_whitespace().collect();
            let at = format!("row {} of {named}", down + 1);
            if parts.len() != letters.len() {
                let (parts, letters) = (parts.len(), letters.len());
                return Err(format!("has {parts} letters in {at}, not {letters}"));
            }
            let up = font.ascent as i32 - 1 - down as i32;
            for ((letter, shape), part) in letters.iter().zip(&mut shapes).zip(parts) {
                let width = part.chars().count() as u32;
                if down == 0 {
                    shape.width = width;
                }
                if width != shape.width || width > MOST_SIDE {
                    return Err(format!(
                        "has {letter:?} {width} pixels across in {at}: each of its rows is as \
                         long as its first, at most {MOST_SIDE}"
                    ));
                }
                for (across, pixel) in (0..).zip(part.chars()) {
                    match pixel {
                        '#' => _ = shape.filled.insert((across, up)),
                        '.' => {}
                        other => {
                            return Err(format!(
                                "has {other:?} in {at}: `#` is a pixel and `.` is clear"
                            ));
                        }
                    }
                }
            }
        }
        Ok(letters.into_iter().zip(shapes).collect())
    }
}

/// The outlines of `filled`, by their corners, each clockwise round what it fills.
///
/// Pixels that meet only at a corner don't join.
fn outlines(filled: &BTreeSet<At>) -> Vec<Vec<At>> {
    // The ways that sides with nothing past them go, by where each starts, its pixel on its right.
    let mut sides: BTreeMap<At, Vec<At>> = BTreeMap::new();
    for &(x, y) in filled {
        let around = [
            ((x, y + 1), (x, y + 1), (1, 0)),
            ((x + 1, y), (x + 1, y + 1), (0, -1)),
            ((x, y - 1), (x + 1, y), (-1, 0)),
            ((x - 1, y), (x, y), (0, 1)),
        ];
        for (past, from, way) in around {
            if !filled.contains(&past) {
                sides.entry(from).or_default().push(way);
            }
        }
    }
    let mut outlines = Vec::new();
    // The first is the lowest of the leftmost: a corner, and never where two pixels' corners meet,
    // since one of those is farther left. So an outline ends as it comes back to its start.
    while let Some(&start) = sides.keys().next() {
        let mut corners = Vec::new();
        let (mut at, mut going) = (start, None);
        while let Some(ways) = sides.get_mut(&at) {
            // Two sides start where pixels meet at a corner. A turn right stays on the same pixel.
            let right = going.map(|(x, y): At| (y, -x));
            let turn = ways.iter().position(|&way| Some(way) == right);
            let way = ways.swap_remove(turn.unwrap_or(0));
            if ways.is_empty() {
                sides.remove(&at);
            }
            if going != Some(way) {
                corners.push(at);
            }
            going = Some(way);
            at = (at.0 + way.0, at.1 + way.1);
        }
        outlines.push(corners);
    }
    outlines
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &str = r####"(
        ascent: 3, descent: 1, gap: 1, spacing: 1, space: 2,
        glyphs: [(letters: "o/,", rows: ["### .#", "#.# #.", "### .."])],
    )"####;

    /// Pixels that meet at a corner keep outlines apart, and a ring that meets itself so has one.
    #[test]
    fn pixels_that_meet_at_a_corner_dont_join() {
        let corners = |filled: &[At]| -> Vec<usize> {
            let outlines = outlines(&filled.iter().copied().collect());
            outlines.iter().map(Vec::len).collect()
        };
        assert_eq!(corners(&[(0, 0), (1, 1), (2, 0)]), [4, 4, 4]);
        let ring = [
            (0, 0),
            (1, 0),
            (2, 0),
            (0, 1),
            (2, 1),
            (0, 2),
            (1, 2),
            (2, 2),
        ];
        assert_eq!(corners(&ring), [4, 4], "it and its hole");
        assert_eq!(corners(&ring[..7]), [10]);
    }

    #[test]
    fn a_pixel_fonts_mistakes_are_told() {
        for (text, told) in [
            (
                SMALL.to_owned(),
                "has 2 letters in row 1 of `letters: \"o/,\"`, not 3",
            ),
            (SMALL.replace("o/,", "oo"), "draws 'o' twice"),
            (
                SMALL
                    .replace("o/,", "o/")
                    .replace("\"### ..\"", "\"## ..\""),
                "has 'o' 2 pixels across in row 3",
            ),
            (
                SMALL.replace("o/,", "o/").replace("### ..", "### .x"),
                "has 'x' in row 3",
            ),
            (
                SMALL.replace("ascent: 3", "ascent: 1"),
                "has `letters: \"o/,\"` drawn in 3 rows",
            ),
            (SMALL.replace("gap: 1", "gap: 99"), "1 to 64 rows"),
            (SMALL.replace("gap: 1,", ""), "doesn't read"),
        ] {
            let error = read(&text).expect_err(told);
            assert!(error.contains(told), "{error}");
        }
    }

    /// A font of capitals draws small letters as them.
    #[test]
    fn small_letters_draw_as_capitals_where_a_font_says_so() {
        let text = SMALL
            .replace("o/,", "O/")
            .replace("space: 2", "space: 2, capitals: true");
        let font = read(&text).expect("a font");
        assert_eq!(font.letters[&'o'].outlines, font.letters[&'O'].outlines);
        assert!(!font.letters.contains_key(&'a'), "it draws no A");
    }
}
