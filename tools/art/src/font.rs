//! Specimens: the letters `.font` files draw, as a player reads them.
//!
//! A specimen shows each font's words large, then every letter it draws, then names at the sizes
//! games show them, plain and outlined over a scene. So whether its letters are even, sit well
//! together and read small is seen before a game uses it.

use std::path::{Path, PathBuf};

use gg_api::Failure;
use gg_type::Typeface;
use serde::Serialize;

use crate::canvas::{Canvas, DARK, LIGHT, WIDTH};
use crate::codes;
use crate::pixel::Picture;

/// What `gg art font` shows.
#[derive(Debug, Default)]
pub struct Showing {
    /// `.font` files, or the engine's own fonts by name, as `gg:round`.
    pub fonts: Vec<PathBuf>,
    /// What each font sets large. None is words that hold most kinds of letter.
    pub words: Option<String>,
    /// A capture that names show over, instead of plain green.
    pub over: Option<PathBuf>,
    pub out: PathBuf,
}

/// The names of the engine's own fonts.
pub fn own() -> impl Iterator<Item = &'static str> {
    gg_type::OWN.iter().map(|(name, _)| *name)
}

/// What a specimen shows.
#[derive(Debug, Serialize)]
pub struct Shown {
    pub picture: PathBuf,
    pub size: [u32; 2],
    pub fonts: Vec<Told>,
}

/// A font's numbers.
#[derive(Debug, Serialize)]
pub struct Told {
    pub font: String,
    /// How heavy it is: 400 is regular and 700 bold.
    pub weight: u32,
    pub letters: usize,
    /// Pairs of letters it kerns.
    pub kerned: usize,
    /// The letters of ASCII it lacks, which text draws from the engine's Inter.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lacks: String,
}

const WORDS: &str = "Hamburgefonts Quick Jolt";
const NAMES: &str = "Ada  Bram  Cleo  Dov  Eli  Willow House  The Old Mill  Elder Oak  Pip  Mira";
const GREEN: [u8; 3] = [124, 186, 88];
const BOARD: [u8; 3] = [70, 94, 108];
const INK: [u8; 3] = [38, 28, 44];

/// Draws a specimen of the fonts.
///
/// # Errors
///
/// - `font.unread`: a font can't be read. The message says what's wrong with it.
/// - `pixel.read`: `over` can't be read.
/// - `pixel.write`: the picture can't be written.
pub fn show(showing: &Showing) -> Result<Shown, Failure> {
    let over = match &showing.over {
        Some(path) => Some(Picture::read(path)?),
        None => None,
    };
    let mut canvas = Canvas::default();
    let mut fonts = Vec::new();
    for path in &showing.fonts {
        let (name, font) = read(path)?;
        let words = showing.words.as_deref().unwrap_or(WORDS);
        let top = canvas.band(format!("{name}: words"), 190, LIGHT);
        write(
            &mut canvas,
            &font,
            words,
            [28.0, f64::from(top) + 122.0],
            124.0,
            INK,
            0.0,
        );
        letters(&mut canvas, &font, &name);
        for (about, color, ink, edge) in [
            ("names, outlined over a scene", GREEN, [255; 3], 0.075),
            ("names on a board", BOARD, [246, 240, 226], 0.0),
            ("names on dark", DARK, [246, 240, 226], 0.0),
            ("names on light", LIGHT, INK, 0.0),
        ] {
            let top = canvas.band(format!("{name}: {about}"), 176, color);
            if let (Some(over), true) = (&over, edge > 0.0) {
                canvas.behind(over, [0, top, WIDTH, 176]);
            }
            let mut down = f64::from(top) + 12.0;
            for size in [44.0, 32.0, 24.0, 18.0, 13.0] {
                down += size;
                if edge > 0.0 {
                    write(
                        &mut canvas,
                        &font,
                        NAMES,
                        [28.0, down],
                        size,
                        INK,
                        edge * size,
                    );
                }
                write(&mut canvas, &font, NAMES, [28.0, down], size, ink, 0.0);
                down += size * 0.24;
            }
        }
        let lacks = (' '..='~').filter(|letter| !font.letters.contains_key(letter));
        fonts.push(Told {
            font: name,
            weight: font.weight,
            letters: font.letters.len(),
            kerned: font.kerning.len(),
            lacks: lacks.collect(),
        });
    }
    let size = canvas.write(&showing.out)?;
    Ok(Shown {
        picture: showing.out.clone(),
        size,
        fonts,
    })
}

/// The font at `path`, or the engine's own of that name, and what to call it.
fn read(path: &Path) -> Result<(String, Typeface), Failure> {
    let name = path.display().to_string();
    let bad = |why: String| Failure::new(codes::FONT_UNREAD, format!("{name} {why}"));
    let own = gg_type::OWN.iter().find(|(own, _)| *own == name);
    let text = match own {
        Some((_, text)) => (*text).to_owned(),
        None => {
            std::fs::read_to_string(path).map_err(|error| bad(format!("can't be read: {error}")))?
        }
    };
    let font = gg_type::read(&text).map_err(bad)?;
    Ok((name, font))
}

/// Every letter of `font`, wrapped.
fn letters(canvas: &mut Canvas, font: &Typeface, name: &str) {
    const SIZE: f64 = 58.0;
    let scale = SIZE / f64::from(font.units);
    let mut lines = vec![String::new()];
    let mut across = 28.0;
    for (&letter, drawn) in &font.letters {
        let wide = f64::from(drawn.advance) * scale + 10.0;
        if across + wide > f64::from(WIDTH) - 28.0 {
            lines.push(String::new());
            across = 28.0;
        }
        across += wide;
        lines.last_mut().expect("a line").push(letter);
    }
    let tall = 72;
    let top = canvas.band(
        format!("{name}: its letters"),
        lines.len() as u32 * tall + 16,
        DARK,
    );
    for (at, line) in (0u32..).zip(lines) {
        let mut across = 28.0;
        let down = f64::from(top + at * tall) + 58.0;
        for letter in line.chars() {
            let one = letter.to_string();
            write(canvas, font, &one, [across, down], SIZE, LIGHT, 0.0);
            across += f64::from(font.letters[&letter].advance) * scale + 10.0;
        }
    }
}

/// Rows a pixel's coverage is taken at.
const FINE: u32 = 5;

/// Writes `words` from `at`, a place on the baseline, `size` pixels an em, its edges `grown` pixels
/// farther out.
fn write(
    canvas: &mut Canvas,
    font: &Typeface,
    words: &str,
    [left, down]: [f64; 2],
    size: f64,
    color: [u8; 3],
    grown: f64,
) {
    let scale = size / f64::from(font.units);
    let (placed, long) = font.set(words);
    // Room for what goes past the line, and for growing.
    let edge = (size * 0.4 + grown).ceil();
    let wide = (f64::from(long) * scale + 2.0 * edge).ceil() as usize + 1;
    let tall = (size * 1.6 + 2.0 * edge).ceil() as usize;
    let baseline = (size * 1.05 + edge).round();
    let start = [left - edge, down.round() - baseline];
    let mut cover = vec![0.0_f64; wide * tall];
    for (letter, from) in placed {
        let from = f64::from(from) * scale + edge + left.fract();
        // Each side, from its upper end down, and which way it goes.
        let mut sides: Vec<([f64; 4], i32)> = Vec::new();
        for outline in font.letters[&letter].sides(4) {
            for (at, a) in outline.iter().enumerate() {
                let b = outline[(at + 1) % outline.len()];
                let [a, b] = [*a, b].map(|at| (from + at.x * scale, baseline - at.y * scale));
                if a.1 < b.1 {
                    sides.push(([a.0, a.1, b.0, b.1], 1));
                } else if b.1 < a.1 {
                    sides.push(([b.0, b.1, a.0, a.1], -1));
                }
            }
        }
        let high = sides
            .iter()
            .map(|(side, _)| side[1])
            .fold(f64::INFINITY, f64::min);
        let low = sides.iter().map(|(side, _)| side[3]).fold(0.0, f64::max);
        let row = |y: f64| (y.max(0.0) * f64::from(FINE)) as usize;
        for row in row(high)..(row(low) + 1).min(tall * FINE as usize) {
            let y = (row as f64 + 0.5) / f64::from(FINE);
            // Where the letter's sides cross the row, and which way.
            let mut crossings: Vec<(f64, i32)> = Vec::new();
            for &([x, top, to, down], way) in &sides {
                if top <= y && y < down {
                    crossings.push((x + (to - x) * (y - top) / (down - top), way));
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            for pair in crossings.windows(2) {
                winding += pair[0].1;
                if winding == 0 {
                    continue;
                }
                let (from, to) = (pair[0].0.max(0.0), pair[1].0.min(wide as f64));
                let mut x = from;
                while x < to {
                    let next = (x.floor() + 1.0).min(to);
                    let at = row / FINE as usize * wide + x as usize;
                    cover[at] = (cover[at] + (next - x) / f64::from(FINE)).min(1.0);
                    x = next;
                }
            }
        }
    }
    if grown > 0.0 {
        cover = grow(&cover, [wide, tall], grown);
    }
    for (at, cover) in cover.iter().enumerate().filter(|(_, cover)| **cover > 0.0) {
        let x = start[0].floor() + (at % wide) as f64;
        let y = start[1] + (at / wide) as f64;
        if x < 0.0 || y < 0.0 || x >= f64::from(WIDTH) || y >= f64::from(canvas.height) {
            continue;
        }
        let (x, y) = (x as u32, y as u32);
        let under = (y * WIDTH + x) as usize * 4;
        let mix = |channel: usize| {
            let under = f64::from(canvas.pixels[under + channel]);
            (under + (f64::from(color[channel]) - under) * cover).round() as u8
        };
        let mixed = [mix(0), mix(1), mix(2)];
        canvas.put(x, y, mixed);
    }
}

/// `cover` reaching `by` pixels farther.
fn grow(cover: &[f64], [wide, tall]: [usize; 2], by: f64) -> Vec<f64> {
    let far = by.ceil() as isize + 1;
    let mut grown = vec![0.0_f64; cover.len()];
    for (at, &cover) in cover.iter().enumerate().filter(|(_, cover)| **cover > 0.0) {
        let (x, y) = ((at % wide) as isize, (at / wide) as isize);
        for dy in -far..=far {
            for dx in -far..=far {
                let (x, y) = (x + dx, y + dy);
                if x < 0 || y < 0 || x >= wide as isize || y >= tall as isize {
                    continue;
                }
                let reach = (by + 0.5 - ((dx * dx + dy * dy) as f64).sqrt()).clamp(0.0, 1.0);
                let to = &mut grown[y as usize * wide + x as usize];
                *to = to.max(cover * reach);
            }
        }
    }
    grown
}
