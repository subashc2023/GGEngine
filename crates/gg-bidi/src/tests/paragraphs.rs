//! Paragraphs' levels and runs, and texts' directions, in cases small enough to read.

use crate::Direction::{LeftToRight, RightToLeft};
use crate::{Bidi, Class, Direction, Run, class, direction};

/// `text`'s runs in visual order, as its text and level.
fn runs(text: &str, given: Option<Direction>) -> Vec<(&str, u8)> {
    let mut bidi = Bidi::default();
    bidi.resolve(text, given);
    bidi.runs()
        .iter()
        .map(|run| (&text[run.bytes.clone()], run.level))
        .collect()
}

#[test]
fn left_to_right_text_is_one_run() {
    assert_eq!(runs("Hello, world!", None), [("Hello, world!", 0)]);
}

#[test]
fn runs_are_in_visual_order() {
    let mixed = "abc אבג def";
    assert_eq!(runs(mixed, None), [("abc ", 0), ("אבג", 1), (" def", 0)]);
    // Right to left, the Latin run is on the left and its level even.
    assert_eq!(runs("אבג abc", None), [("abc", 2), ("אבג ", 1)]);
    // Numbers run left to right, in right-to-left text too.
    assert_eq!(runs("אבג 123", None), [("123", 2), ("אבג ", 1)]);
}

#[test]
fn the_direction_given_wins() {
    let mut bidi = Bidi::default();
    assert_eq!(bidi.resolve("abc", Some(RightToLeft)), RightToLeft);
    assert_eq!(bidi.levels(), [2, 2, 2]);
    assert_eq!(bidi.resolve("אבג", Some(LeftToRight)), LeftToRight);
    assert_eq!(bidi.levels(), [1, 1, 1]);
    // Without a strong character, a paragraph runs left to right.
    assert_eq!(bidi.resolve("123", None), LeftToRight);
}

#[test]
fn a_run_is_right_to_left_at_odd_levels() {
    let run = |level| Run { bytes: 0..1, level };
    assert_eq!(run(0).direction(), LeftToRight);
    assert_eq!(run(1).direction(), RightToLeft);
    assert_eq!(run(2).direction(), LeftToRight);
}

#[test]
fn empty_text_has_no_runs() {
    let mut bidi = Bidi::default();
    bidi.resolve("abc", None);
    assert_eq!(bidi.resolve("", None), LeftToRight);
    assert!(bidi.levels().is_empty());
    assert!(bidi.runs().is_empty());
}

/// An embedding's initiator and terminator take the level before them, so they split no run.
#[test]
fn removed_characters_take_the_level_before_them() {
    let mut bidi = Bidi::default();
    bidi.resolve("\u{202B}abc\u{202C}d", None);
    assert_eq!(bidi.levels(), [0, 2, 2, 2, 2, 0]);
    let mut bidi = Bidi::default();
    bidi.resolve("a\u{200D}b", Some(RightToLeft));
    assert_eq!(bidi.levels(), [2, 2, 2]);
}

/// Whitespace at the line's end and before a separator takes the paragraph's level, L1.
#[test]
fn trailing_whitespace_takes_the_paragraphs_level() {
    let mut bidi = Bidi::default();
    bidi.resolve("אבג \u{202A} ", Some(LeftToRight));
    assert_eq!(bidi.levels(), [1, 1, 1, 0, 0, 0]);
    bidi.resolve("abc \tdef", Some(RightToLeft));
    assert_eq!(bidi.levels(), [2, 2, 2, 1, 1, 2, 2, 2]);
}

/// What a paragraph separator ends, embeddings and isolates, doesn't reach past it.
#[test]
fn a_paragraph_separator_starts_another_paragraph() {
    let mut bidi = Bidi::default();
    bidi.resolve("\u{202E}abc\ndef", Some(LeftToRight));
    assert_eq!(bidi.levels(), [0, 1, 1, 1, 0, 0, 0, 0]);
    bidi.resolve("\u{2067}abc\ndef\u{2069}", Some(LeftToRight));
    assert_eq!(bidi.levels(), [0, 2, 2, 2, 0, 0, 0, 0, 0]);
}

/// A pair of brackets around text of the other direction takes its context's, N0, so that the
/// pair stays with the right-to-left text around it.
#[test]
fn brackets_take_their_contexts_direction() {
    let runs = runs("אב (cd) גד", None);
    assert_eq!(runs, [(") גד", 1), ("cd", 2), ("אב (", 1)]);
}

#[test]
fn direction_is_the_first_strong_characters() {
    assert_eq!(direction("123 abc"), Some(LeftToRight));
    assert_eq!(direction("123 אבג abc"), Some(RightToLeft));
    assert_eq!(direction("«مرحبا»"), Some(RightToLeft));
}

#[test]
fn direction_skips_isolates() {
    assert_eq!(direction("\u{2067}אבג\u{2069} abc"), Some(LeftToRight));
    // Without a matching PDI, an isolate runs to the paragraph's end.
    assert_eq!(direction("\u{2068}abc"), None);
    // A PDI that matches nothing is skipped.
    assert_eq!(direction("\u{2069}אבג"), Some(RightToLeft));
    let mut bidi = Bidi::default();
    assert_eq!(bidi.resolve("\u{2067}אבג\u{2069}", None), LeftToRight);
}

#[test]
fn direction_is_none_without_a_strong_character() {
    for text in ["", "123", " !?", "\u{0661}\u{0662}", "\u{202B}1\u{202C}"] {
        assert_eq!(direction(text), None, "{text:?}");
    }
}

/// An isolate's depth resets at a paragraph separator, past which the scan goes on.
#[test]
fn direction_scans_past_paragraph_separators() {
    assert_eq!(direction("123\nabc"), Some(LeftToRight));
    assert_eq!(direction("\u{2066}abc\nאבג"), Some(RightToLeft));
}

/// The classes the variants' docs name as examples.
#[test]
fn classes_are_as_documented() {
    let examples = [
        ("aZé", Class::L),
        ("אב", Class::R),
        ("ابܐހ", Class::AL),
        ("09", Class::EN),
        ("+-", Class::ES),
        ("#$%°€", Class::ET),
        ("\u{0660}\u{0669}", Class::AN),
        (",./:\u{00A0}", Class::CS),
        ("\u{0300}", Class::NSM),
        ("\u{200D}\u{0000}", Class::BN),
        ("\n\r\u{2029}\u{001C}\u{0085}", Class::B),
        ("\t\u{000B}\u{001F}", Class::S),
        (" \u{000C}\u{2028}", Class::WS),
        ("!&", Class::ON),
        ("\u{202A}", Class::LRE),
        ("\u{202D}", Class::LRO),
        ("\u{202B}", Class::RLE),
        ("\u{202E}", Class::RLO),
        ("\u{202C}", Class::PDF),
        ("\u{2066}", Class::LRI),
        ("\u{2067}", Class::RLI),
        ("\u{2068}", Class::FSI),
        ("\u{2069}", Class::PDI),
        // Unassigned in the Hebrew, Arabic and currency symbols' blocks, and noncharacters.
        ("\u{05FF}", Class::R),
        ("\u{07BF}", Class::AL),
        ("\u{20CF}", Class::ET),
        ("\u{FDD0}\u{FFFF}", Class::BN),
    ];
    for (characters, expected) in examples {
        for character in characters.chars() {
            assert_eq!(class(character), expected, "{character:?}");
        }
    }
}

/// Whole-paragraph resolution carries embeddings, isolates and bracket pairs across soft wraps,
/// while applying rule L1 independently to each visual line.
#[test]
fn line_runs_preserve_paragraph_context_across_soft_wraps() {
    let mut bidi = Bidi::default();

    // RLE spanning a soft break keeps the second visual line at level 2.
    let emb = "\u{202B}abc \u{2028}def\u{202C}";
    let sep = emb.find('\u{2028}').unwrap();
    assert_eq!(bidi.resolve_paragraphs(emb, Some(LeftToRight)), LeftToRight);
    let line1: Vec<_> = bidi
        .line_runs(0..sep)
        .iter()
        .map(|run| (&emb[run.bytes.clone()], run.level))
        .collect();
    // Trailing space on line 1 resets to paragraph level 0 by L1.
    assert_eq!(line1, [("\u{202B}", 0), ("abc", 2), (" ", 0)]);
    let line2: Vec<_> = bidi
        .line_runs((sep + '\u{2028}'.len_utf8())..emb.len())
        .iter()
        .map(|run| (&emb[run.bytes.clone()], run.level))
        .collect();
    assert_eq!(line2, [("def\u{202C}", 2)]);

    // Bracket pair spanning a soft break still pairs by N0 in RTL context.
    let br = "אב (\u{2028}cd) גד";
    let sep = br.find('\u{2028}').unwrap();
    assert_eq!(bidi.resolve_paragraphs(br, None), RightToLeft);
    let line1: Vec<_> = bidi
        .line_runs(0..sep)
        .iter()
        .map(|run| (&br[run.bytes.clone()], run.level))
        .collect();
    assert_eq!(line1, [("אב (", 1)]);
    let line2: Vec<_> = bidi
        .line_runs((sep + '\u{2028}'.len_utf8())..br.len())
        .iter()
        .map(|run| (&br[run.bytes.clone()], run.level))
        .collect();
    assert_eq!(line2, [(") גד", 1), ("cd", 2)]);

    // Empty range clears runs and returns an empty slice.
    assert!(bidi.line_runs(sep..sep).is_empty());
    assert!(bidi.line_runs(0..0).is_empty());
}

/// Mid-character byte boundaries in `line_runs` never emit a run reaching outside `bytes`.
#[test]
fn line_runs_stays_within_mid_character_byte_ranges() {
    let mut bidi = Bidi::default();
    // 'a' = 0..1, 'א' = 1..3 (2 bytes), 'b' = 3..4, '\u{2028}' = 4..7 (3 bytes), 'ג' = 7..9.
    let text = "aאb\u{2028}ג";
    bidi.resolve_paragraphs(text, None);

    // Mid-character `bytes.end` inside 'א' (at byte 2) floors to 'a' (0..1).
    let runs = bidi.line_runs(0..2);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].bytes, 0..1);
    assert_eq!(&text[runs[0].bytes.clone()], "a");

    // Range strictly inside a multi-byte character emits no runs.
    assert!(bidi.line_runs(1..2).is_empty());
    assert!(bidi.line_runs(2..3).is_empty());
    assert!(bidi.line_runs(4..6).is_empty());

    // Mid-character `bytes.start` skips the straddling character, leaving only complete ones.
    let runs = bidi.line_runs(2..4);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].bytes, 3..4);
    assert_eq!(&text[runs[0].bytes.clone()], "b");

    // Past-end `bytes.end` clamps cleanly to the resolved text length.
    let full: Vec<_> = bidi.line_runs(0..text.len()).to_vec();
    let clamped: Vec<_> = bidi.line_runs(0..(text.len() + 10)).to_vec();
    assert_eq!(clamped, full);

    // Exhaustive check across all start/end pairs including mid-UTF-8 and past-end bounds.
    for start in 0..=(text.len() + 2) {
        for end in 0..=(text.len() + 2) {
            for run in bidi.line_runs(start..end) {
                assert!(
                    run.bytes.start >= start && run.bytes.end <= end,
                    "run {:?} escaped {:?} for {text:?}",
                    run.bytes,
                    start..end
                );
                assert!(text.is_char_boundary(run.bytes.start));
                assert!(text.is_char_boundary(run.bytes.end));
            }
        }
    }
}
