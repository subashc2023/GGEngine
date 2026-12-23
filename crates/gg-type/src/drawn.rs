//! Fonts drawn as strokes of a pen, and their cuts.
//!
//! ```ron
//! (
//!     // Heights over the baseline, in hundredths of an em: of capitals and digits, of an x, of a
//!     // b's stem, and of a p's foot.
//!     lines: (cap: 70, x: 51, up: 74, down: -19),
//!     // How thick stems are, bars as a share of that, and how strokes end and turn.
//!     pen: (weight: 15, thin: 0.9, ends: Round, corners: Round),
//!     // Clear room between two straight stems.
//!     spacing: 13,
//!     space: 24,
//!     letters: {
//!         'n': "M 0 0 L 0 51 M 0 30 *0.6 V 18 52 H 36 33 L 36 0",
//!     },
//! )
//! ```
//!
//! The strokes are [`pen`]'s paths. A letter is drawn by its outside: its leftmost and
//! rightmost points, and its points on the lines, are where the pen's edge goes, not its middle. So
//! a letter keeps its height and its place on the line at any weight.
//!
//! What a font leaves out, the engine makes if it can: an accented letter from its letter and the
//! accents drawn as `´`, `` ` ``, `ˆ`, `˜`, `¨`, `˚`, `ˇ` and `¸`.

use std::collections::BTreeMap;
use std::f64::consts::PI;

use gg_core::math::{DVec2, libm};
use serde::Deserialize;

use crate::pen::{self, End, Outline, Pen, Stroke};
use crate::space::{self, Edges};
use crate::{Letter, OWN, Point, Typeface};

/// Font units a hundredth of an em. 8,192 to an em leaves a curve's points no kinks.
const UNIT: f64 = 81.92;
const UNITS: i32 = 8192;

/// The most letters a font draws.
const MOST_LETTERS: usize = 4096;

/// How far from its end a flared stroke widens, of a capital's height.
const FLARED: f64 = 0.34;

/// A `.font` file of strokes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Drawn {
    lines: Lines,
    pen: Nib,
    spacing: f64,
    space: f64,
    /// How far a quarter turn's handles reach to its corner: a circle's by default, squarer above.
    #[serde(default = "circle")]
    square: f64,
    /// Has small letters draw as capitals, this much as large.
    small: Option<f64>,
    letters: BTreeMap<char, String>,
}

fn circle() -> f64 {
    0.5523
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lines {
    cap: f64,
    x: f64,
    up: f64,
    down: f64,
}

/// The pen, as a file tells of it.
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Nib {
    weight: f64,
    thin: f64,
    /// How far a broad nib leans, in degrees.
    #[serde(default)]
    lean: f64,
    ends: End,
    corners: Corners,
    /// How much wider than the pen straight strokes end, as stems cut in stone do: a share of it.
    #[serde(default)]
    flare: f64,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
enum Corners {
    Round,
    Sharp,
}

/// A `.font` file that cuts another.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cut {
    from: String,
    /// How thick its stems are, in hundredths of an em.
    weight: Option<f64>,
    /// How wide its letters are, by the font's own.
    #[serde(default = "one")]
    width: f64,
    /// How far it leans to the right, in degrees.
    #[serde(default)]
    slant: f64,
    /// Clear room between two straight stems.
    spacing: Option<f64>,
    /// Has small letters draw as capitals, this much as large.
    small: Option<f64>,
}

fn one() -> f64 {
    1.0
}

/// The font that the file `text` draws.
pub(crate) fn read(text: &str) -> Result<Typeface, String> {
    let drawn: Drawn = crate::parsed(text)?;
    let plain = Cut {
        from: String::new(),
        weight: None,
        width: 1.0,
        slant: 0.0,
        spacing: None,
        small: None,
    };
    made(&drawn, &plain)
}

/// The font that the file `text` cuts.
pub(crate) fn cut(text: &str) -> Result<Typeface, String> {
    let cut: Cut = crate::parsed(text)?;
    let Some((_, own)) = OWN.iter().find(|(name, _)| *name == cut.from) else {
        let names: Vec<&str> = OWN.iter().map(|(name, _)| *name).collect();
        return Err(format!(
            "cuts {:?}, which isn't one of the engine's fonts: {}",
            cut.from,
            names.join(", ")
        ));
    };
    if own.contains("glyphs:") {
        let plain = cut.weight.is_none() && cut.spacing.is_none() && cut.small.is_none();
        if !plain || cut.width != 1.0 || cut.slant != 0.0 {
            return Err(format!(
                "cuts {:?}, whose pixels only draw as they are",
                cut.from
            ));
        }
        return crate::pixel::read(own);
    }
    let drawn: Drawn = crate::parsed(own)?;
    made(&drawn, &cut)
}

/// Letters made of others with an accent, each as the letter, its accent, then the two as one.
const ACCENTED: &str = "a´á a`à aˆâ a˜ã a¨ä a˚å c¸ç cˇč c´ć e´é e`è eˆê e¨ë eˇě ı´í ı`ì ıˆî ı¨ï \
    n˜ñ n´ń nˇň o´ó o`ò oˆô o˜õ o¨ö rˇř s´ś sˇš s¸ş u´ú u`ù uˆû u¨ü u˚ů y´ý y¨ÿ z´ź zˇž g˘ğ \
    A´Á A`À AˆÂ A˜Ã A¨Ä A˚Å C¸Ç CˇČ C´Ć E´É E`È EˆÊ E¨Ë EˇĚ I´Í I`Ì IˆÎ I¨Ï I˙İ \
    N˜Ñ N´Ń NˇŇ O´Ó O`Ò OˆÔ O˜Õ O¨Ö RˇŘ S´Ś SˇŠ S¸Ş U´Ú U`Ù UˆÛ U¨Ü U˚Ů Y´Ý Y¨Ÿ Z´Ź ZˇŽ G˘Ğ";

/// A letter's strokes and outlines, in hundredths of an em.
#[derive(Clone, Default)]
struct Shape {
    outlines: Vec<Outline>,
    edges: Option<Edges>,
}

fn made(drawn: &Drawn, cut: &Cut) -> Result<Typeface, String> {
    let weight = cut.weight.unwrap_or(drawn.pen.weight);
    let Lines { cap, x, up, down } = drawn.lines;
    let within = |value: f64, least: f64, most: f64| (least..=most).contains(&value);
    let checks = [
        (
            within(cap, 10.0, 200.0) && within(x, 10.0, cap),
            "`lines`' `cap` and `x` are 10 to 200, x the lower",
        ),
        (
            within(up, x, 200.0) && within(down, -100.0, 0.0),
            "`lines`' `up` is x to 200 and `down` -100 to 0",
        ),
        (
            within(weight, 1.0, x / 2.0),
            "`weight` is from 1 to half an x's height",
        ),
        (within(drawn.pen.thin, 0.1, 2.0), "`thin` is 0.1 to 2"),
        (within(drawn.pen.flare, 0.0, 1.0), "`flare` is 0 to 1"),
        (within(cut.width, 0.3, 3.0), "`width` is 0.3 to 3"),
        (
            within(cut.slant, -30.0, 30.0),
            "`slant` is -30 to 30 degrees",
        ),
        (
            within(cut.small.or(drawn.small).unwrap_or(1.0), 0.3, 1.0),
            "`small` is 0.3 to 1",
        ),
        (within(drawn.square, 0.3, 1.0), "`square` is 0.3 to 1"),
        (within(drawn.space, 0.0, 100.0), "`space` is 0 to 100"),
    ];
    if let Some((_, why)) = checks.iter().find(|(good, _)| !good) {
        return Err(format!("has a number out of bounds: {why}"));
    }
    if drawn.letters.len() > MOST_LETTERS {
        return Err(format!("draws over {MOST_LETTERS} letters"));
    }
    let radians = |degrees: f64| degrees * (PI / 180.0);
    let lean = radians(drawn.pen.lean);
    // Bars thicken half as fast as stems, as an e and an s have room for little more.
    let bars = drawn.pen.weight
        + (weight - drawn.pen.weight) * if weight > drawn.pen.weight { 0.5 } else { 1.0 };
    let pen = Pen {
        half: DVec2::new(weight, bars * drawn.pen.thin) / 2.0,
        way: DVec2::new(libm::cos(lean), libm::sin(lean)),
        ends: drawn.pen.ends,
        round: drawn.pen.corners == Corners::Round,
    };
    // Heavier stems take half their room from inside a letter, and half from a wider letter.
    let wider = cut.width * (1.0 + (weight - drawn.pen.weight) * 0.018);
    let slant = libm::tan(radians(cut.slant));
    let mut shapes: BTreeMap<char, Shape> = BTreeMap::new();
    // Each letter, the one whose strokes it's drawn with, and how large.
    let small = cut.small.or(drawn.small);
    let mut drawings: BTreeMap<char, (char, f64)> = BTreeMap::new();
    drawings.extend(drawn.letters.keys().map(|&letter| (letter, (letter, 1.0))));
    if let Some(small) = small {
        let capitals = ('A'..='Z').filter(|capital| drawn.letters.contains_key(capital));
        drawings.extend(capitals.map(|capital| (capital.to_ascii_lowercase(), (capital, small))));
        if drawn.letters.contains_key(&'I') {
            drawings.insert('ı', ('I', small));
        }
    }
    for (letter, (from, large)) in drawings {
        let strokes = strokes(drawn, from, 0)
            .map_err(|problem| format!("has {from:?}, whose path {problem}"))?;
        let sized = strokes.iter().map(|stroke| stroke.map(&|at| at * large));
        let strokes: Vec<Stroke> = sized.collect();
        let top = if from.is_lowercase() { x } else { cap * large };
        // A smaller capital's pen is a little smaller, so its weight is about the others'.
        let pen = Pen {
            half: pen.half * (1.0 + large) / 2.0,
            ..pen
        };
        let mut strokes = fitted(&strokes, &pen, top, wider);
        for stroke in &mut strokes {
            stroke.flare(drawn.pen.flare, cap * FLARED);
        }
        let outlines = strokes.iter().flat_map(|stroke| stroke.outlines(&pen));
        let lean = |outline: Outline| -> Outline {
            let leant = outline
                .into_iter()
                .map(|(at, on)| (DVec2::new(at.x + at.y * slant, at.y), on));
            leant.collect()
        };
        let outlines: Vec<Outline> = outlines.map(lean).collect();
        let edges = Edges::of(&outlines, slant);
        shapes.insert(letter, Shape { outlines, edges });
    }
    accented(&mut shapes, drawn.lines, small, slant);
    let room = space::Room {
        spacing: cut.spacing.unwrap_or(drawn.spacing),
        cap,
    };
    let edges = shapes
        .iter()
        .filter_map(|(&letter, shape)| Some((letter, shape.edges.as_ref()?)));
    let spaced = space::spaced(&edges.collect(), &room);
    let units = |hundredths: f64| (hundredths * UNIT).round() as i32;
    let mut letters = BTreeMap::from([(
        ' ',
        Letter {
            advance: units(drawn.space * cut.width),
            outlines: Vec::new(),
        },
    )]);
    letters.insert('\u{a0}', letters[&' '].clone());
    for (&letter, shape) in &shapes {
        let [start, advance] = spaced
            .bearings
            .get(&letter)
            .copied()
            .unwrap_or([0.0, drawn.space]);
        let point = |&(at, on): &(DVec2, bool)| Point {
            x: units(at.x + start),
            y: units(at.y),
            on,
        };
        let outlines = shape
            .outlines
            .iter()
            .map(|outline| outline.iter().map(point).collect());
        let outlines: Vec<Vec<Point>> = outlines.collect();
        if (outlines.iter().flatten()).any(|at| at.x.abs().max(at.y.abs()) > i32::from(i16::MAX)) {
            return Err(format!("has {letter:?} drawn over four ems from its start"));
        }
        letters.insert(
            letter,
            Letter {
                advance: units(advance),
                outlines,
            },
        );
    }
    let kerning = spaced
        .kerning
        .into_iter()
        .map(|(pair, by)| (pair, units(by)))
        .collect();
    // The rest of a line 1.2 ems tall goes over it and under it by halves, about its capitals.
    let over = ((120.0 - cap) / 2.0 + cap).max(up + 6.0);
    Ok(Typeface {
        units: UNITS,
        ascent: units(over),
        descent: units((over - 120.0).min(down - 1.0)),
        // A stem of 9 hundredths is a regular weight, and 14 a bold one.
        weight: (400.0 + (weight - 9.0) * 60.0).clamp(100.0, 1000.0) as u32,
        letters,
        kerning,
    })
}

/// The strokes of `letter`, as deep as `depth` letters name each other.
fn strokes(drawn: &Drawn, letter: char, depth: u32) -> Result<Vec<Stroke>, String> {
    if depth > 4 {
        return Err("names letters that name each other".to_owned());
    }
    let path = drawn.letters.get(&letter);
    let path = path.ok_or_else(|| format!("names {letter:?}, which the font doesn't draw"))?;
    pen::read(path, drawn.square, &mut |other| {
        strokes(drawn, other, depth + 1)
    })
}

/// `strokes`, drawn by their outside, as paths of `pen`'s middle, `wider` times as wide.
/// `top` is how high it stands, a capital's height or an x's.
fn fitted(strokes: &[Stroke], pen: &Pen, top: f64, wider: f64) -> Vec<Stroke> {
    let bounds = strokes.iter().map(Stroke::bounds);
    let [low, high] = bounds.fold([DVec2::INFINITY, DVec2::NEG_INFINITY], |[a, b], [c, d]| {
        [a.min(c), b.max(d)]
    });
    let half = DVec2::new(pen.half_width(DVec2::Y), pen.half_width(DVec2::X));
    // How far the pen's middle is in from a point as high as `y`: all of its half height on the
    // lines and past them, and none halfway between two.
    let across = high.x - low.x;
    // What's hardly wider than the pen, as a comma, has no room to give up on its right.
    let give = ((across / half.x - 2.8) / 1.2).clamp(0.0, 1.0);
    let to = move |at: DVec2| {
        let share = give * (at.x - low.x) / across.max(1e-6);
        let up = (at.y / top).clamp(0.0, 1.0);
        DVec2::new(
            at.x * wider + half.x * (1.0 - 2.0 * share),
            at.y + half.y * (1.0 - 2.0 * up),
        )
    };
    strokes.iter().map(|stroke| stroke.map(&to)).collect()
}

/// Adds the [`ACCENTED`] letters whose letter and accent are in `shapes`.
fn accented(shapes: &mut BTreeMap<char, Shape>, lines: Lines, small: Option<f64>, slant: f64) {
    for made in ACCENTED.split_whitespace() {
        let mut parts = made.chars();
        let (Some(letter), Some(accent), Some(whole)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Some(under), Some(over)) = (shapes.get(&letter), shapes.get(&accent)) else {
            continue;
        };
        if shapes.contains_key(&whole) {
            continue;
        }
        let up = match small {
            Some(small) if letter.is_lowercase() => lines.cap * small - lines.x,
            _ if letter.is_uppercase() => lines.cap - lines.x,
            _ => 0.0,
        };
        // A cedilla hangs from the baseline. The rest are drawn as over an x.
        let up = if accent == '¸' { 0.0 } else { up };
        let middle = |shape: &Shape| {
            let across = shape
                .outlines
                .iter()
                .flatten()
                .map(|(at, _)| at.x - at.y * slant);
            let [low, high] = across.fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], x| {
                [low.min(x), high.max(x)]
            });
            (low + high) / 2.0
        };
        let by = DVec2::new(middle(under) - middle(over) + up * slant, up);
        let mut outlines = under.outlines.clone();
        outlines.extend(
            over.outlines.iter().map(|outline| -> Outline {
                outline.iter().map(|&(at, on)| (at + by, on)).collect()
            }),
        );
        // It's spaced as its letter is, so an accent doesn't push its neighbors away.
        let shape = Shape {
            outlines,
            edges: under.edges.clone(),
        };
        shapes.insert(whole, shape);
    }
}
