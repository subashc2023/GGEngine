//! `src/tables.rs`, generated from Unicode's files, and every code point's lookups against them.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use super::ucd::{self, class_named, code_points, records};
use crate::{Bracket, Class, Script, bracket, class, script};

/// U+0000 to U+10FFFF.
const CODE_POINTS: usize = 0x11_0000;

/// Unicode's data as `ucd/` holds it, parsed once for the tests that read it.
static DATA: LazyLock<Data> = LazyLock::new(Data::parse);

/// Unicode's data, by code point.
struct Data {
    /// The Unicode version every file is of, such as `17.0.0`.
    version: String,
    /// Each code point's bidirectional class.
    classes: Vec<Class>,
    /// Each code point's script's tag.
    scripts: Vec<[u8; 4]>,
    /// Each paired bracket, its pair, and whether it opens, sorted.
    brackets: Vec<(u32, u32, bool)>,
}

impl Data {
    /// Parses `ucd/`'s files, checking every total of code points they state.
    fn parse() -> Self {
        let aliases = ucd::read("PropertyValueAliases.txt");
        let derived = ucd::read("DerivedBidiClass.txt");
        let listed = ucd::read("Scripts.txt");
        let paired = ucd::read("BidiBrackets.txt");
        let version = ucd::version(&derived).to_owned();
        for text in [&aliases, &listed, &paired] {
            assert_eq!(ucd::version(text), version, "the files are of one version");
        }

        // Classes' and scripts' long names, as DerivedBidiClass.txt and Scripts.txt write them, to
        // their short ones.
        let mut class_names = HashMap::new();
        let mut script_tags = HashMap::new();
        for fields in records(&aliases) {
            match fields[..] {
                ["bc", short, long, ..] => {
                    class_names.insert(long, short);
                }
                ["sc", short, long, ..] => {
                    script_tags.insert(long, short);
                }
                _ => {}
            }
        }

        // The defaults of the `@missing` lines, later ones over earlier ones, then the data.
        let mut classes = vec![Class::L; CODE_POINTS];
        for line in derived.lines() {
            let Some(missing) = line.strip_prefix("# @missing:") else {
                continue;
            };
            let fields: Vec<&str> = missing.split(';').map(str::trim).collect();
            let class = class_named(class_names[fields[1]]);
            for code in code_points(fields[0]) {
                classes[code as usize] = class;
            }
        }
        for fields in records(&derived) {
            let class = class_named(fields[1]);
            for code in code_points(fields[0]) {
                classes[code as usize] = class;
            }
        }
        // The total after each class's lines counts its defaults too.
        let mut section = None;
        for line in derived.lines() {
            if let Some(long) = line.strip_prefix("# Bidi_Class=") {
                section = Some(class_named(class_names[long.trim()]));
            } else if let Some(total) = line.strip_prefix("# Total code points:") {
                let class = section.take().expect("a class's total follows its name");
                let counted = classes.iter().filter(|&&each| each == class).count();
                assert_eq!(counted.to_string(), total.trim(), "{class:?}'s code points");
            }
        }

        let mut scripts = vec![Script::UNKNOWN.tag(); CODE_POINTS];
        // The code points listed since the last total, which follows each script's lines.
        let mut counted = 0;
        for line in listed.lines() {
            if let Some(total) = line.strip_prefix("# Total code points:") {
                assert_eq!(counted.to_string(), total.trim(), "code points of a script");
                counted = 0;
            } else if let Some(fields) = records(line).next() {
                let tag = script_tags[fields[1]].as_bytes();
                let tag = tag.try_into().expect("a tag of four letters");
                for code in code_points(fields[0]) {
                    scripts[code as usize] = tag;
                    counted += 1;
                }
            }
        }

        let mut brackets: Vec<(u32, u32, bool)> = records(&paired)
            .map(|fields| {
                let code = *code_points(fields[0]).start();
                let pair = *code_points(fields[1]).start();
                assert!(
                    matches!(fields[2], "o" | "c"),
                    "U+{code:04X} opens or closes"
                );
                (code, pair, fields[2] == "o")
            })
            .collect();
        brackets.sort_unstable();

        Self {
            version,
            classes,
            scripts,
            brackets,
        }
    }
}

/// `src/tables.rs` as `data` makes it.
fn generate(data: &Data) -> String {
    let mut out = CLASSES.trim_start().replace("{version}", &data.version);
    for (start, end, class) in ranges(&data.classes, Class::L) {
        writeln!(out, "    (0x{start:04X}, 0x{end:04X}, {class:?}),").expect("written");
    }
    out.push_str(SCRIPTS);
    for (start, end, tag) in ranges(&data.scripts, Script::UNKNOWN.tag()) {
        let tag = std::str::from_utf8(&tag).expect("a tag in ASCII");
        writeln!(out, "    (0x{start:04X}, 0x{end:04X}, *b\"{tag}\"),").expect("written");
    }
    out.push_str(BRACKETS);
    for &(code, pair, opens) in &data.brackets {
        writeln!(out, "    (0x{code:04X}, 0x{pair:04X}, {opens}),").expect("written");
    }
    out.push_str("];\n");
    out
}

/// `src/tables.rs` to its classes' ranges, from the line after the quote, `{version}` for the
/// version of Unicode.
const CLASSES: &str = r"
//! Unicode {version}'s data that the crate reads: bidirectional classes, scripts and brackets.
//!
//! Generated from `ucd/` by a test, which fails while this file differs from what it generates:
//! after the files there change, `GG_UPDATE_REFERENCES=1 cargo test -p gg-bidi tables` writes it
//! again. The data is Unicode's, under the Unicode License v3 in `ucd/LICENSE.txt`.

use crate::Class::{self, *};

/// The bidirectional classes of the code points that aren't L, from DerivedBidiClass.txt with its
/// defaults: sorted, disjoint, inclusive ranges, neighbors of one class merged.
pub(crate) const CLASSES: &[(u32, u32, Class)] = &[
";

/// `src/tables.rs` from its classes' ranges to its scripts'.
const SCRIPTS: &str = r"];

/// The scripts of the code points Scripts.txt lists, by the tags PropertyValueAliases.txt gives
/// their names: sorted, disjoint, inclusive ranges, neighbors of one script merged.
pub(crate) const SCRIPTS: &[(u32, u32, [u8; 4])] = &[
";

/// `src/tables.rs` from its scripts' ranges to its brackets.
const BRACKETS: &str = r"];

/// The paired brackets of BidiBrackets.txt: each one, its pair, and whether it opens, sorted.
pub(crate) const BRACKETS: &[(u32, u32, bool)] = &[
";

/// The longest stretches of code points of one value in `values` but `missing`, inclusive.
fn ranges<T: Copy + PartialEq>(values: &[T], missing: T) -> Vec<(u32, u32, T)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < values.len() {
        let value = values[start];
        let mut end = start;
        while end + 1 < values.len() && values[end + 1] == value {
            end += 1;
        }
        if value != missing {
            ranges.push((start as u32, end as u32, value));
        }
        start = end + 1;
    }
    ranges
}

/// The tables are what Unicode's files in `ucd/` generate.
///
/// `GG_UPDATE_REFERENCES=1` writes them again instead, after the files change.
#[test]
fn the_tables_are_generated_from_the_ucd() {
    let generated = generate(&DATA);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tables.rs");
    if std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1") {
        fs::write(&path, &generated).expect("written");
        println!("wrote {}", path.display());
        return;
    }
    let kept = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("can't read {}: {error}", path.display()));
    let line = kept
        .lines()
        .zip(generated.lines())
        .position(|(kept, generated)| kept != generated)
        .unwrap_or(kept.lines().count().min(generated.lines().count()));
    assert!(
        kept == generated,
        "{} isn't what ucd/ generates, from its line {}; after a change to ucd/ or to the \
         generator, `GG_UPDATE_REFERENCES=1 cargo test -p gg-bidi tables` writes it again",
        path.display(),
        line + 1
    );
}

#[test]
fn every_characters_class_is_the_ucds() {
    for (code, &expected) in DATA.classes.iter().enumerate() {
        if let Some(character) = char::from_u32(code as u32) {
            assert_eq!(class(character), expected, "U+{code:04X}");
        }
    }
}

#[test]
fn every_characters_script_is_the_ucds() {
    for (code, &expected) in DATA.scripts.iter().enumerate() {
        if let Some(character) = char::from_u32(code as u32) {
            assert_eq!(script(character).tag(), expected, "U+{code:04X}");
        }
    }
}

/// Each bracket pairs with its pair and with that one's canonical equivalent, and nothing else is
/// a bracket.
#[test]
fn every_characters_bracket_is_the_ucds() {
    for code in 0..CODE_POINTS as u32 {
        let Some(character) = char::from_u32(code) else {
            continue;
        };
        let listed = DATA
            .brackets
            .binary_search_by_key(&code, |&(code, _, _)| code);
        let Ok(listed) = listed else {
            assert_eq!(bracket(character), None, "U+{code:04X}");
            continue;
        };
        let (_, pair, opens) = DATA.brackets[listed];
        assert_eq!(DATA.classes[code as usize], Class::ON, "U+{code:04X}");
        let found = bracket(character).expect("a bracket");
        assert_eq!(found.opens, opens, "U+{code:04X}");
        let pair = char::from_u32(pair).and_then(bracket).expect("its pair");
        assert_eq!(found.opening, pair.opening, "U+{code:04X} pairs");
        assert_ne!(found.opens, pair.opens, "U+{code:04X} pairs");
    }
    let angle = |code| char::from_u32(code).and_then(bracket);
    let opening = Some(Bracket {
        opening: 0x3008,
        opens: true,
    });
    let closing = Some(Bracket {
        opening: 0x3008,
        opens: false,
    });
    assert_eq!([angle(0x2329), angle(0x3008)], [opening; 2]);
    assert_eq!([angle(0x232A), angle(0x3009)], [closing; 2]);
}
