//! What's drawn as strokes comes out as letters should: as tall as their lines at any weight, and
//! as far apart as they look.

use super::*;

fn own(name: &str) -> Typeface {
    let (_, text) = OWN
        .iter()
        .find(|(own, _)| *own == name)
        .expect("one of them");
    read(text).expect(name)
}

fn cut(settings: &str) -> Typeface {
    read(&format!("(from: \"gg:round\", {settings})")).expect(settings)
}

/// The least and greatest places of `letter`'s outlines, in ems.
fn bounds(font: &Typeface, letter: char) -> [DVec2; 2] {
    let sides = font.letters[&letter].sides(8);
    let start = [DVec2::INFINITY, DVec2::NEG_INFINITY];
    let [low, high] =
        (sides.iter().flatten()).fold(start, |[low, high], &at| [low.min(at), high.max(at)]);
    [low, high].map(|at| at / f64::from(font.units))
}

/// Twice the area an outline goes round, less than 0 if clockwise.
fn area(sides: &[DVec2]) -> f64 {
    let next = sides.iter().cycle().skip(1);
    sides.iter().zip(next).map(|(a, b)| a.perp_dot(*b)).sum()
}

/// Every font of the engine's draws the letters names are made of, each with something to see.
#[test]
fn the_engines_fonts_draw_names() {
    for (name, _) in OWN {
        let font = own(name);
        for letter in ('A'..='Z')
            .chain('a'..='z')
            .chain('0'..='9')
            .chain(".,!?'-:".chars())
        {
            let drawn = font.letters.get(&letter);
            let drawn = drawn.unwrap_or_else(|| panic!("{name} lacks {letter:?}"));
            assert!(
                !drawn.outlines.is_empty() && drawn.advance > 0,
                "{name} {letter:?}"
            );
        }
        for (letter, drawn) in &font.letters {
            for outline in &drawn.outlines {
                assert!(outline.len() > 2, "{name} {letter:?}");
            }
        }
    }
}

/// A letter keeps its height, and its place on the line, however heavy it's cut.
#[test]
fn weight_leaves_letters_on_their_lines() {
    for weight in [8, 14, 20] {
        let font = cut(&format!("weight: {weight}"));
        for (letter, low, high) in [
            ('H', 0.0, 0.7),
            ('x', 0.0, 0.52),
            ('p', -0.2, 0.53),
            ('o', -0.01, 0.53),
        ] {
            let [from, to] = bounds(&font, letter);
            assert!(
                (from.y - low).abs() < 0.004,
                "{letter:?} at {weight}: {from}"
            );
            assert!((to.y - high).abs() < 0.004, "{letter:?} at {weight}: {to}");
        }
        let [from, to] = bounds(&font, 'l');
        let stem = to.x - from.x;
        assert!(
            (stem - f64::from(weight) / 100.0).abs() < 0.001,
            "{weight}: {stem}"
        );
    }
    assert!(cut("weight: 8").weight < 400 && cut("weight: 14").weight == 700);
}

/// Every stroke's outline goes round what it fills the same way, so strokes that cross leave no
/// hole, and a ring's inside goes the other way.
#[test]
fn strokes_fill_and_rings_dont() {
    let font = own("gg:round");
    for letter in ['x', 'n', 'A', 'k', '4'] {
        for sides in font.letters[&letter].sides(4) {
            assert!(area(&sides) < 0.0, "{letter:?}");
        }
    }
    let ring = font.letters[&'o'].sides(8);
    let areas: Vec<f64> = ring.iter().map(|sides| area(sides)).collect();
    assert_eq!(areas.len(), 2);
    assert!(areas.iter().any(|&area| area < 0.0) && areas.iter().any(|&area| area > 0.0));
}

/// Letters are set by how they look: an A leans in to a V, two stems stand as told, and digits all
/// take one room, so a count doesn't move as it changes.
#[test]
fn letters_stand_as_far_apart_as_they_look() {
    let font = cut("spacing: 10");
    assert!(font.kerning[&('A', 'V')] < -300 && font.kerning[&('T', 'o')] < -200);
    assert!(!font.kerning.contains_key(&('H', 'H')));
    let [from, to] = bounds(&font, 'H');
    let room = f64::from(font.letters[&'H'].advance) / f64::from(font.units) - (to.x - from.x);
    assert!((room - 0.1).abs() < 0.005, "{room}");
    let one = font.letters[&'1'].advance;
    assert!(('0'..='9').all(|digit| font.letters[&digit].advance == one));
    // Its arm and the stem beside it keep half a stem's room.
    let arm =
        bounds(&font, 'T')[1].x - f64::from(font.letters[&'T'].advance) / f64::from(font.units);
    let kern = font.kerning.get(&('T', 'h')).copied().unwrap_or(0);
    let gap = bounds(&font, 'h')[0].x + f64::from(kern) / f64::from(font.units) - arm;
    assert!(gap > 0.045, "{gap}");
    let (placed, wide) = font.set("AV");
    let apart = font.letters[&'A'].advance + font.kerning[&('A', 'V')];
    assert_eq!(placed, [('A', 0), ('V', apart)]);
    assert_eq!(wide, apart + font.letters[&'V'].advance);
}

/// An accented letter is made of its letter and its accent, over it, and takes the letter's room.
#[test]
fn accents_go_over_their_letters() {
    for (letter, whole) in [('e', 'é'), ('E', 'É'), ('o', 'ö'), ('ı', 'í')] {
        for font in [own("gg:round"), own("gg:carved"), cut("slant: 10")] {
            assert_eq!(font.letters[&whole].advance, font.letters[&letter].advance);
            let ([_, plain], [_, over]) = (bounds(&font, letter), bounds(&font, whole));
            assert!(over.y > plain.y + 0.08, "{whole:?}: {over} over {plain}");
        }
    }
}

/// A cut changes what it names: its width, its lean, and its small letters.
#[test]
fn a_cut_is_as_its_file_says() {
    let width = |font: &Typeface, letter| {
        let [from, to] = bounds(font, letter);
        to.x - from.x
    };
    let plain = own("gg:round");
    assert!(width(&cut("width: 0.8"), 'H') < width(&plain, 'H') * 0.85);
    assert!(width(&cut("slant: 12"), 'l') > width(&plain, 'l') + 0.1);
    let small = cut("small: 0.8");
    let [from, to] = bounds(&small, 'h');
    assert!(
        (from.y, to.y).0.abs() < 0.004 && (to.y - 0.56).abs() < 0.004,
        "{to}"
    );
    assert_eq!(
        read("(from: \"gg:pixel\")").expect("a font").letters.len(),
        own("gg:pixel").letters.len()
    );
}

/// What's wrong with a file is told, by its letter.
#[test]
fn a_drawn_fonts_mistakes_are_told() {
    let font = |letters: &str| {
        format!(
            "(lines: (cap: 70, x: 50, up: 75, down: -20), pen: (weight: 10, thin: 1, ends: Round, \
             corners: Round), spacing: 10, space: 20, letters: {{ {letters} }})"
        )
    };
    assert!(read(&font("'l': \"M 0 0 L 0 75\"")).is_ok());
    for (text, told) in [
        (
            font("'l': \"L 0 75\""),
            "has 'l', whose path has \"L\" before a stroke's `M`",
        ),
        (font("'l': \"M 0 0 L 0\""), "ends where a number should be"),
        (
            font("'l': \"M 0 0 L 0 up\""),
            "has \"up\" where a number should be",
        ),
        (font("'l': \"M 0 0 Q 0 75\""), "which is none of `M`"),
        (font("'l': \"M 0 0\""), "has a stroke of no length"),
        (font("'l': \"M 0 0 L 0 0\""), "goes nowhere at 0 0"),
        (
            font("'l': \"M 0 0 *99 L 0 75\""),
            "`*` takes a width from 0.05 to 8",
        ),
        (
            font("'l': \"@m\""),
            "names 'm', which the font doesn't draw",
        ),
        (font("'l': \"@l\""), "names letters that name each other"),
        (font("'l': \"M 0 0 L 900 0\""), "drawn over four ems"),
        (
            font("").replace("weight: 10", "weight: 80"),
            "`weight` is from 1",
        ),
        (font("").replace("spacing: 10,", ""), "doesn't read"),
        (
            "(from: \"gg:serif\")".to_owned(),
            "isn't one of the engine's fonts: gg:round, ",
        ),
        (
            "(from: \"gg:pixel\", weight: 9)".to_owned(),
            "whose pixels only draw as they are",
        ),
        (
            "(from: \"gg:round\", width: 9)".to_owned(),
            "`width` is 0.3 to 3",
        ),
    ] {
        let error = read(&text).expect_err(told);
        assert!(error.contains(told), "{error}, not {told}");
    }
}
