//! Script runs, and scripts, in cases small enough to read.

use crate::{Script, script, script_runs};

/// `text`'s script runs, as their text and script.
fn runs(text: &str) -> Vec<(&str, Script)> {
    let mut runs = Vec::new();
    script_runs(text, |bytes, script| runs.push((&text[bytes], script)));
    runs
}

#[test]
fn latin_and_arabic_split() {
    let runs = runs("hello مرحبا");
    assert_eq!(runs, [("hello ", Script::LATIN), ("مرحبا", Script::ARABIC)]);
}

#[test]
fn greek_cyrillic_and_hebrew_split() {
    let runs = runs("αβγ абв שלום");
    let split = [
        ("αβγ ", Script::GREEK),
        ("абв ", Script::CYRILLIC),
        ("שלום", Script::HEBREW),
    ];
    assert_eq!(runs, split);
}

#[test]
fn digits_and_spaces_join_the_run_they_are_in() {
    assert_eq!(runs("abc 123 def"), [("abc 123 def", Script::LATIN)]);
    let runs = runs("مرحبا 123 abc");
    assert_eq!(
        runs,
        [("مرحبا 123 ", Script::ARABIC), ("abc", Script::LATIN)]
    );
}

#[test]
fn leading_weak_characters_take_the_first_strong_script() {
    assert_eq!(runs("123 «αβγ»"), [("123 «αβγ»", Script::GREEK)]);
    // An unassigned code point is UNKNOWN, weak too.
    assert_eq!(runs("\u{0378}abc"), [("\u{0378}abc", Script::LATIN)]);
}

#[test]
fn inherited_marks_join_their_base() {
    let runs = runs("\u{0301}e\u{0301}ب\u{064E}");
    let split = [
        ("\u{0301}e\u{0301}", Script::LATIN),
        ("ب\u{064E}", Script::ARABIC),
    ];
    assert_eq!(runs, split);
}

#[test]
fn weak_text_is_one_common_run() {
    assert_eq!(runs("123 !?"), [("123 !?", Script::COMMON)]);
    assert!(runs("").is_empty());
}

#[test]
fn a_closing_bracket_takes_its_openings_script() {
    let split = [
        ("a(", Script::LATIN),
        ("ب", Script::ARABIC),
        (")c", Script::LATIN),
    ];
    assert_eq!(runs("a(ب)c"), split);
    let split = [
        ("ب (", Script::ARABIC),
        ("a [", Script::LATIN),
        ("ب", Script::ARABIC),
        ("] c", Script::LATIN),
        (") ب", Script::ARABIC),
    ];
    assert_eq!(runs("ب (a [ب] c) ب"), split);
    // Opened before the first strong script, a pair takes that one.
    assert_eq!(runs("(abc)"), [("(abc)", Script::LATIN)]);
}

/// A closing bracket pairs with the latest opening it matches, and those after that opening
/// that nothing closed are dropped.
#[test]
fn a_closing_bracket_pairs_as_bidi_pairs_brackets() {
    let split = [
        ("a(", Script::LATIN),
        ("ب[", Script::ARABIC),
        (")", Script::LATIN),
        ("ب]", Script::ARABIC),
    ];
    assert_eq!(runs("a(ب[)ب]"), split);
    // U+2329 pairs with U+3009, its canonical equivalent's pair.
    let split = [
        ("a\u{2329}", Script::LATIN),
        ("ب", Script::ARABIC),
        ("\u{3009}", Script::LATIN),
    ];
    assert_eq!(runs("a\u{2329}ب\u{3009}"), split);
}

/// Past 64 openings, the oldest are dropped, and their closing brackets take no script.
#[test]
fn openings_past_the_ring_drop_the_oldest() {
    let text = format!("a({}ب{})b", "[".repeat(64), "]".repeat(64));
    let split = [
        (format!("a({}", "[".repeat(64)), Script::LATIN),
        ("ب".to_owned(), Script::ARABIC),
        (format!("{})b", "]".repeat(64)), Script::LATIN),
    ];
    let got: Vec<(String, Script)> = runs(&text)
        .into_iter()
        .map(|(text, script)| (text.to_owned(), script))
        .collect();
    assert_eq!(got, split);
    // The `(` was dropped: its `)` stays in the Arabic run, where `b` breaks from it.
    let text = format!("a({}ب){}", "[".repeat(64), "]".repeat(64));
    let runs = runs(&text);
    assert_eq!(runs[1], ("ب)", Script::ARABIC));
}

#[test]
fn scripts_are_their_tags() {
    assert_eq!(script('a'), Script::LATIN);
    assert_eq!(script('α'), Script::GREEK);
    assert_eq!(script('б'), Script::CYRILLIC);
    assert_eq!(script('ب'), Script::ARABIC);
    assert_eq!(script('א'), Script::HEBREW);
    assert_eq!(script('1'), Script::COMMON);
    assert_eq!(script('\u{0301}'), Script::INHERITED);
    assert_eq!(script('\u{0378}'), Script::UNKNOWN);
    assert_eq!(script('中').tag(), *b"Hani");
    assert_eq!(Script::ARABIC.tag(), *b"Arab");
    assert_eq!(format!("{:?}", Script::LATIN), "Script(\"Latn\")");
}
