//! Typefaces as text: `.font` files, made into the TrueType fonts that the rest of the engine reads.
//!
//! A `.font` file is one of three:
//!
//! - `pixel`: letters drawn as rows of pixels.
//! - `drawn`: letters drawn as strokes of a pen, so one drawing has every weight. The engine
//!   spaces and kerns them itself, by how near their edges come.
//! - A cut of another, in a weight, width and slant of its own:
//!   `(from: "gg:round", weight: 18)`. The engine's own are [`OWN`].
//!
//! Outlines are what the rest of a font needs. So shaping, wrapping, outlines, shadows, fallback
//! and packages take one as any other font.
//!
//! `cargo gg api gg_type::drawn` and `gg_type::pen` print how a font of strokes is written, and
//! `gg_type::pixel` one of pixels.
//!
//! It's a crate of its own so that development builds compile it optimized, and so that `gg art`
//! shows the letters a game draws.

mod drawn;
mod pen;
mod pixel;
mod space;
mod truetype;

use std::collections::BTreeMap;

use gg_core::math::DVec2;
use serde::Deserialize;
use serde::de::IgnoredAny;

/// The extension of a font drawn as text.
pub const EXTENSION: &str = "font";

/// The engine's own fonts, by the names `from` takes, with their files.
pub const OWN: [(&str, &str); 5] = [
    ("gg:round", include_str!("fonts/round.font")),
    ("gg:carved", include_str!("fonts/carved.font")),
    ("gg:punch", include_str!("fonts/punch.font")),
    ("gg:pixel", include_str!("fonts/pixel.font")),
    ("gg:arcade", include_str!("fonts/arcade.font")),
];

/// A font: its letters' outlines, and how they're set side by side.
#[derive(Clone, Debug)]
pub struct Typeface {
    /// Font units in an em.
    pub units: i32,
    /// Font units over the baseline, and under it, that a line takes.
    pub ascent: i32,
    pub descent: i32,
    /// How heavy it is, from 1 to 1,000: 400 is regular and 700 bold.
    pub weight: u32,
    pub letters: BTreeMap<char, Letter>,
    /// What's added to the first letter's advance before the second, in font units.
    pub kerning: BTreeMap<(char, char), i32>,
}

/// A letter of a [`Typeface`], in font units.
#[derive(Clone, Debug, Default)]
pub struct Letter {
    /// From its start to the next letter's.
    pub advance: i32,
    /// Each is closed, and clockwise round what it fills, +Y up. A point is on the outline, or is
    /// the control of a quadratic curve between the two next to it, as TrueType's are: between two
    /// controls, the outline passes halfway.
    pub outlines: Vec<Vec<Point>>,
}

/// A point of a [`Letter`]'s outline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
    /// Whether the outline passes through it.
    pub on: bool,
}

/// What tells a `.font` file's form.
#[derive(Deserialize)]
struct Form {
    from: Option<IgnoredAny>,
    pen: Option<IgnoredAny>,
}

/// `text` as a `T`, whose optional fields it gives without `Some`.
fn parsed<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
    let options = ron::Options::default();
    let options = options.with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
    let read = options.from_str(text);
    read.map_err(|error| format!("doesn't read: {error}"))
}

/// The font that the `.font` file `text` draws. The error says what's wrong with it, after the
/// file's name.
pub fn read(text: &str) -> Result<Typeface, String> {
    let form: Form = parsed(text)?;
    match (form.from, form.pen) {
        (None, None) => pixel::read(text),
        (None, Some(_)) => drawn::read(text),
        (Some(_), _) => drawn::cut(text),
    }
}

impl Typeface {
    /// Its file: the tables of the OpenType specification that shaping and outlines read.
    pub fn file(&self) -> Vec<u8> {
        truetype::file(self)
    }

    /// Where each of `text`'s letters starts, from 0, and where the next would, in font units. It
    /// leaves out those the font lacks.
    pub fn set(&self, text: &str) -> (Vec<(char, i32)>, i32) {
        let (mut placed, mut at, mut last) = (Vec::new(), 0, None);
        for letter in text.chars() {
            let Some(drawn) = self.letters.get(&letter) else {
                continue;
            };
            if let Some(last) = last {
                at += self.kerning.get(&(last, letter)).copied().unwrap_or(0);
            }
            placed.push((letter, at));
            at += drawn.advance;
            last = Some(letter);
        }
        (placed, at)
    }
}

impl Letter {
    /// Its outlines as straight sides, each curve in `steps`.
    pub fn sides(&self, steps: u32) -> Vec<Vec<DVec2>> {
        let outlines = self.outlines.iter().map(|outline| {
            let place = |point: Point| DVec2::new(f64::from(point.x), f64::from(point.y));
            let mut sides = Vec::new();
            for (at, &point) in outline.iter().enumerate() {
                if point.on {
                    sides.push(place(point));
                    continue;
                }
                let count = outline.len();
                let [before, after] =
                    [outline[(at + count - 1) % count], outline[(at + 1) % count]];
                let end = |other: Point| match other.on {
                    true => place(other),
                    false => (place(other) + place(point)) / 2.0,
                };
                let (from, control, to) = (end(before), place(point), end(after));
                // The points on the outline add themselves.
                let first = u32::from(before.on);
                let last = steps - u32::from(after.on);
                for step in first..=last {
                    let t = f64::from(step) / f64::from(steps);
                    let s = 1.0 - t;
                    sides.push(from * (s * s) + control * (2.0 * s * t) + to * (t * t));
                }
            }
            sides
        });
        outlines.collect()
    }
}

#[cfg(test)]
mod tests;
