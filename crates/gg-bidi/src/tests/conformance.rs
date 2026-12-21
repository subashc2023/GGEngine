//! Unicode's conformance tests of the algorithm: every case of BidiTest.txt, by classes, and of
//! BidiCharacterTest.txt, by text.
//!
//! Each case's levels are checked, `x` standing for a character X9 removes, and so is its visual
//! order, which leaves those characters out. BidiCharacterTest.txt's cases check the paragraph's
//! level too.

use super::ucd::{self, class_named};
use crate::bidi::removed;
use crate::{Bidi, Class, Direction, class};

/// The cases whose failures a message shows.
const SHOWN: usize = 10;

fn fixture(name: &str) -> String {
    let text = ucd::read(name);
    let classes = ucd::read("DerivedBidiClass.txt");
    assert_eq!(ucd::version(&text), ucd::version(&classes), "{name}");
    assert!(text.trim_end().ends_with("# EOF"), "{name} is incomplete");
    text
}

#[test]
fn every_case_of_bidi_test_passes() {
    let text = fixture("BidiTest.txt");
    let mut bidi = Bidi::default();
    let mut levels: Vec<Option<u8>> = Vec::new();
    let mut order: Vec<usize> = Vec::new();
    let mut classes: Vec<Class> = Vec::new();
    // Unicode counts input rows. A row can request up to three paragraph directions.
    let mut rows = 0usize;
    let mut total = None;
    let mut cases = 0;
    let mut failures = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if let Some(listed) = line.strip_prefix("@Levels:") {
            levels = listed.split_whitespace().map(level).collect();
            continue;
        }
        if let Some(listed) = line.strip_prefix("@Reorder:") {
            order = listed.split_whitespace().map(index).collect();
            continue;
        }
        if let Some(count) = line.strip_prefix("#Total Count:") {
            total = Some(count.trim().parse::<usize>().expect("a row count"));
        }
        // Other lines that start with @ are for later versions.
        if line.is_empty() || line.starts_with('#') || line.starts_with('@') {
            continue;
        }
        let (input, directions) = line.split_once(';').expect("classes; directions");
        classes.clear();
        classes.extend(input.split_whitespace().map(class_named));
        let directions = u8::from_str_radix(directions.trim(), 16).expect("directions in hex");
        assert!((1..=7).contains(&directions), "invalid directions: {line}");
        rows += 1;
        let tried = [
            (1, None),
            (2, Some(Direction::LeftToRight)),
            (4, Some(Direction::RightToLeft)),
        ];
        for (bit, direction) in tried {
            if directions & bit == 0 {
                continue;
            }
            cases += 1;
            bidi.resolve_classes(&classes, direction);
            let starts: Vec<usize> = (0..classes.len()).collect();
            let got = Resolved::of(&mut bidi, &classes, &starts);
            if got.levels != levels || got.order != order {
                failures.push(format!(
                    "line {}: {input} as {direction:?}: levels {:?}, order {:?}; wanted \
                     {levels:?}, {order:?}",
                    number + 1,
                    got.levels,
                    got.order
                ));
            }
        }
    }
    println!("BidiTest.txt: {cases} cases");
    assert_eq!(rows, total.expect("BidiTest.txt's total input count"));
    assert!(cases > 0, "BidiTest.txt has cases");
    assert!(
        failures.is_empty(),
        "{} of BidiTest.txt's {cases} cases failed:\n{}",
        failures.len(),
        failures[..failures.len().min(SHOWN)].join("\n")
    );
}

#[test]
fn every_case_of_bidi_character_test_passes() {
    let text = fixture("BidiCharacterTest.txt");
    let mut bidi = Bidi::default();
    let mut cases = 0;
    let mut failures = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split(';').collect();
        let [codes, direction, paragraph, levels, order] = fields[..] else {
            panic!("line {} has five fields", number + 1);
        };
        let input: String = codes
            .split_whitespace()
            .map(|code| u32::from_str_radix(code, 16).expect("a code point in hex"))
            .map(|code| char::from_u32(code).expect("a character"))
            .collect();
        let direction = match direction {
            "0" => Some(Direction::LeftToRight),
            "1" => Some(Direction::RightToLeft),
            "2" => None,
            other => panic!("line {}: no direction is {other}", number + 1),
        };
        let paragraph = match paragraph {
            "0" => Direction::LeftToRight,
            "1" => Direction::RightToLeft,
            other => panic!("line {}: no paragraph level is {other}", number + 1),
        };
        let levels: Vec<Option<u8>> = levels.split_whitespace().map(level).collect();
        let order: Vec<usize> = order.split_whitespace().map(index).collect();

        cases += 1;
        let resolved = bidi.resolve(&input, direction);
        let classes: Vec<Class> = input.chars().map(class).collect();
        let starts: Vec<usize> = input.char_indices().map(|(start, _)| start).collect();
        let got = Resolved::of(&mut bidi, &classes, &starts);
        if resolved != paragraph || got.levels != levels || got.order != order {
            failures.push(format!(
                "line {}: {codes} as {direction:?}: {resolved:?}, levels {:?}, order {:?}; wanted \
                 {paragraph:?}, {levels:?}, {order:?}",
                number + 1,
                got.levels,
                got.order
            ));
        }
    }
    println!("BidiCharacterTest.txt: {cases} cases");
    assert!(cases > 0, "BidiCharacterTest.txt has cases");
    assert!(
        failures.is_empty(),
        "{} of BidiCharacterTest.txt's {cases} cases failed:\n{}",
        failures.len(),
        failures[..failures.len().min(SHOWN)].join("\n")
    );
}

/// A case's result, as the files write it.
struct Resolved {
    /// Each character's level, `None` where X9 removes it.
    levels: Vec<Option<u8>>,
    /// The characters X9 keeps, by their indices, in visual order.
    order: Vec<usize>,
}

impl Resolved {
    /// What `bidi` resolved of `classes`, whose characters start at the bytes `starts`.
    fn of(bidi: &mut Bidi, classes: &[Class], starts: &[usize]) -> Self {
        assert_eq!(
            bidi.levels().len(),
            classes.len(),
            "one level per character"
        );
        let levels = (bidi.levels().iter().zip(classes))
            .map(|(&level, &class)| (!removed(class)).then_some(level))
            .collect();
        let mut order = Vec::new();
        for run in bidi.runs() {
            let first = starts.partition_point(|&start| start < run.bytes.start);
            let end = starts.partition_point(|&start| start < run.bytes.end);
            let kept = (first..end).filter(|&index| !removed(classes[index]));
            if run.level % 2 == 1 {
                order.extend(kept.rev());
            } else {
                order.extend(kept);
            }
        }
        Self { levels, order }
    }
}

/// A level as the files write it: `x` for a character X9 removes.
fn level(word: &str) -> Option<u8> {
    (word != "x").then(|| word.parse().expect("a level"))
}

/// An index as the files write it.
fn index(word: &str) -> usize {
    word.parse().expect("an index")
}
