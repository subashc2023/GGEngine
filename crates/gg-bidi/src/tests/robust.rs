//! Inputs that must not panic: random text of every class, embeddings and isolates past the
//! deepest level, pops that match nothing, 64 KiB of brackets, and lone marks.
//!
//! Each input is resolved in each direction, and what comes back is checked: a level per
//! character, no level past the deepest, and runs and script runs that hold every byte once.

use crate::Direction::{LeftToRight, RightToLeft};
use crate::{Bidi, Class, Direction, class, direction, script_runs};

/// Characters of every class, brackets among them, of several scripts.
const PALETTE: &[char] = &[
    'a', 'Z', 'é', 'α', 'б', '中', 'א', 'ב', 'ب', 'ا', 'ܐ', '1', '۱', '+', '-', '$', '%', '°',
    '\u{0661}', ',', '.', ':', '/', '\u{00A0}', '\u{0300}', '\u{064B}', '\u{200D}', '\u{00AD}',
    '\u{0000}', '\n', '\r', '\u{2029}', '\t', '\u{001F}', ' ', '\u{2003}', '\u{2028}', '!', '&',
    '(', ')', '[', ']', '{', '}', '\u{2329}', '\u{232A}', '\u{3008}', '\u{3009}', '\u{0F3A}',
    '\u{0F3B}', '\u{169B}', '\u{169C}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}',
    '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{0378}', '\u{FDD0}', '😀',
];

/// The deepest level a character resolves to: max_depth, then one more by I1 or I2.
const DEEPEST: u8 = 126;

/// SplitMix64, so that each run tries the same strings.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    /// A string of up to `longest` characters of the palette.
    fn text(&mut self, longest: usize) -> String {
        let length = self.below(longest + 1);
        (0..length)
            .map(|_| PALETTE[self.below(PALETTE.len())])
            .collect()
    }
}

/// Resolves `text` in each direction and checks what comes back.
fn check(bidi: &mut Bidi, text: &str) {
    let characters = text.chars().count();
    let found = direction(text);
    for given in [None, Some(LeftToRight), Some(RightToLeft)] {
        let resolved = bidi.resolve(text, given);
        let wanted: Option<Direction> = given.or(found);
        assert_eq!(resolved, wanted.unwrap_or(LeftToRight), "{text:?}");
        let levels = bidi.levels().to_vec();
        assert_eq!(levels.len(), characters, "{text:?}");
        assert!(levels.iter().all(|&level| level <= DEEPEST), "{text:?}");
        let mut runs = bidi.runs().to_vec();
        runs.sort_by_key(|run| run.bytes.start);
        let mut end = 0;
        let mut character = 0;
        for (index, run) in runs.iter().enumerate() {
            assert_eq!(run.bytes.start, end, "{text:?}: runs hold every byte once");
            assert!(run.bytes.end > run.bytes.start, "{text:?}: no run is empty");
            end = run.bytes.end;
            for _ in text[run.bytes.clone()].chars() {
                assert_eq!(levels[character], run.level, "{text:?}");
                character += 1;
            }
            if let Some(before) = index.checked_sub(1) {
                assert_ne!(runs[before].level, run.level, "{text:?}: runs are longest");
            }
        }
        assert_eq!(end, text.len(), "{text:?}");
    }
    let mut end = 0;
    script_runs(text, |bytes, _| {
        assert_eq!(
            bytes.start, end,
            "{text:?}: script runs hold every byte once"
        );
        assert!(bytes.end > bytes.start, "{text:?}: no script run is empty");
        end = bytes.end;
    });
    assert_eq!(end, text.len(), "{text:?}");
}

#[test]
fn the_palette_holds_every_class() {
    let classes = [
        Class::L,
        Class::R,
        Class::AL,
        Class::EN,
        Class::ES,
        Class::ET,
        Class::AN,
        Class::CS,
        Class::NSM,
        Class::BN,
        Class::B,
        Class::S,
        Class::WS,
        Class::ON,
        Class::LRE,
        Class::LRO,
        Class::RLE,
        Class::RLO,
        Class::PDF,
        Class::LRI,
        Class::RLI,
        Class::FSI,
        Class::PDI,
    ];
    for wanted in classes {
        let held = PALETTE.iter().any(|&character| class(character) == wanted);
        assert!(held, "the palette holds {wanted:?}");
    }
}

#[test]
fn random_text_resolves() {
    let mut random = Random(0x6767_B1D1);
    let mut bidi = Bidi::default();
    for _ in 0..20_000 {
        let text = random.text(48);
        check(&mut bidi, &text);
    }
    for _ in 0..200 {
        let text = random.text(4_000);
        check(&mut bidi, &text);
    }
}

/// Every pair of the palette's characters, and each alone.
#[test]
fn every_pair_of_characters_resolves() {
    let mut bidi = Bidi::default();
    for &first in PALETTE {
        check(&mut bidi, &first.to_string());
        for &second in PALETTE {
            check(&mut bidi, &format!("{first}{second}"));
        }
    }
}

/// Embeddings and isolates past max_depth, and pops that match nothing.
#[test]
fn deep_and_unmatched_formatting_resolves() {
    let mut bidi = Bidi::default();
    let openings = [
        '\u{202A}', '\u{202B}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}',
    ];
    let closings = ['\u{202C}', '\u{2069}'];
    for &opening in &openings {
        for &closing in &closings {
            let deep = opening.to_string().repeat(300);
            let shut = closing.to_string().repeat(300);
            check(&mut bidi, &format!("{deep}aב1(ب){shut}c"));
            check(&mut bidi, &format!("{shut}aב{deep}"));
            check(&mut bidi, &format!("{deep}\n{shut}\u{0300}"));
        }
    }
    // Every opening in turn, then every closing, past the deepest level.
    let mixed: String = openings.iter().cycle().take(400).collect();
    let shut: String = closings.iter().cycle().take(400).collect();
    check(&mut bidi, &format!("{mixed}a1ب{shut}"));
    check(&mut bidi, &format!("{shut}{mixed}"));
}

/// 64 KiB of brackets, matched and not, around text of both directions.
#[test]
fn long_brackets_resolve() {
    let mut bidi = Bidi::default();
    let half = 32 * 1024;
    check(&mut bidi, &"(".repeat(2 * half));
    check(&mut bidi, &")".repeat(2 * half));
    check(&mut bidi, &"()".repeat(half));
    check(
        &mut bidi,
        &format!("{}aב{}", "(".repeat(half), ")".repeat(half)),
    );
    check(
        &mut bidi,
        &format!("{}ב1{}", "[".repeat(half), "]".repeat(half)),
    );
    check(&mut bidi, &"(a[ב{1}".repeat(half / 8));
    check(&mut bidi, &"(ב)(a)[".repeat(half / 8));
    check(&mut bidi, &"\u{2329}ب\u{3009}a".repeat(half / 4));
}

/// Marks with nothing before them, or only formatting.
#[test]
fn lone_marks_resolve() {
    let mut bidi = Bidi::default();
    check(&mut bidi, "\u{0300}");
    check(&mut bidi, &"\u{0300}".repeat(1_000));
    check(&mut bidi, "\u{2067}\u{0300}\u{2069}\u{0300}");
    check(&mut bidi, "\u{202E}(\u{0300}\u{202C}\u{0300})\u{0300}");
    check(&mut bidi, "\u{200D}\u{0300}\u{202A}\u{0300}\u{202C}");
}

/// Text with paragraph separators resolves as its paragraphs do apart, in the direction given.
#[test]
fn paragraphs_resolve_apart() {
    let mut random = Random(0xB1D1_0002);
    let mut whole = Bidi::default();
    let mut apart = Bidi::default();
    for _ in 0..5_000 {
        let text = format!("{}\n{}", random.text(24), random.text(24));
        for given in [LeftToRight, RightToLeft] {
            whole.resolve(&text, Some(given));
            let mut levels = Vec::new();
            for paragraph in text.split_inclusive(|character| class(character) == Class::B) {
                apart.resolve(paragraph, Some(given));
                levels.extend_from_slice(apart.levels());
            }
            assert_eq!(whole.levels(), levels, "{text:?} as {given:?}");
        }
    }
}
