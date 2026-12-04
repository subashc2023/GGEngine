use std::path::Path;

use super::*;

/// The sound file `text` rendered, take 0.
fn rendered(text: &str) -> DecodedSound {
    DecodedSound::decode(Path::new("target.sound"), text.as_bytes().to_vec()).expect("rendered")
}

/// A guess at a sound file's numbers refines to near them, and to the same file each time.
#[test]
fn a_guess_refines_toward_its_target() {
    let target = rendered(
        "Sound(seconds: 0.5, layers: [
            Tone(hz: 440, level: Envelope(attack: 0.01, decay: 0.2, peak: 0.5)),
            Noise(level: 0.1, filter: Band(low: 2000, high: 4000)),
        ])",
    );
    let guess = "// A guess.
Sound(seconds: 0.5, layers: [
    Tone(hz: 400, level: Envelope(attack: 0.03, decay: 0.1, peak: 0.3)),
    Noise(level: 0.2, filter: Band(low: 1500, high: 5000)),
])";
    let refined = refine_sound(Path::new("guess.sound"), guess, &target, 120).expect("refined");
    assert!(refined.before_db > 8.0, "{refined:?}");
    assert!(refined.after_db < 1.5, "{refined:?}");
    assert_eq!((refined.numbers, refined.tries), (7, 120), "{refined:?}");
    // Its pitch within a cent or so, and its layout as written.
    assert!(refined.text.contains("hz: 439."), "{}", refined.text);
    let names = |text: &str| -> Vec<String> {
        let line = |line: &str| line.split(':').next().unwrap_or_default().to_owned();
        text.lines().map(line).collect()
    };
    assert_eq!(names(&refined.text), names(guess));
    let refine = || refine_sound(Path::new("guess.sound"), guess, &target, 40).expect("refined");
    assert_eq!(refine(), refine());
}

/// A fit refines nearer its recording, sharpening the attacks its window blurred.
#[test]
fn a_fit_refines_nearer() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio/focus.wav");
    let bytes = std::fs::read(&path).expect("a recording");
    let recording = DecodedSound::decode(&path, bytes).expect("decoded");
    let fit = recording.fit(16, 6, "focus.wav").expect("fitted");
    let refined =
        refine_sound(Path::new("focus.sound"), &fit.text, &recording, 200).expect("refined");
    assert!(
        refined.after_db < refined.before_db - 3.0,
        "{refined:?}\n{}",
        fit.text
    );
    // The distance is that of the text as written.
    let written = rendered(&refined.text);
    let (_, compared) = written.compared(&recording.drawn(&written, COMPARED));
    assert_eq!(compared.distance_db, refined.after_db);
}

/// Frequencies, levels, times, `q`, ratios and pitches move; ranges, pans, the sound's length and
/// what's no number stay.
#[test]
fn what_moves() {
    let text = "Sound(seconds: 1, variants: 2, level: 0.8, layers: [
        Tone(
            at: 0.1, seconds: 0.5, hz: Curve([(0, 300), (0.4, 600)]), pan: -0.5,
            level: Envelope(attack: 0.01, decay: 0.2, sustain: 0.1, peak: 0.6),
            fm: Fm(ratio: 2, depth: Range(10, 20)),
            filter: LowPass(hz: 900, q: 2),
        ),
        Noise(color: Pink, level: Range(0.1, 0.2), filter: Band(low: 100, high: 2000)),
        Recording(file: \"click.wav\", pitch: 1.5),
    ])";
    let moved: Vec<(&str, Kind, Option<usize>)> = (searched(text).iter())
        .map(|searched| {
            (
                &text[searched.number.at.clone()],
                searched.kind,
                searched.value,
            )
        })
        .collect();
    use Kind::*;
    assert_eq!(
        moved,
        [
            ("0.8", Level, Some(0)),
            ("0.1", Seconds, None),
            ("0.5", Seconds, None),
            ("0", Seconds, None),
            ("300", Hz, Some(1)),
            ("0.4", Seconds, None),
            ("600", Hz, Some(1)),
            ("0.01", Seconds, None),
            ("0.2", Seconds, None),
            ("0.1", Level, Some(2)),
            ("0.6", Level, Some(2)),
            ("2", Ratio, None),
            ("900", Hz, Some(4)),
            ("2", Q, None),
            ("100", Hz, Some(6)),
            ("2000", Hz, Some(7)),
            ("1.5", Ratio, None),
        ]
    );
    // A value's points move together, and each alone.
    let moves = moves(&searched(text));
    assert_eq!(moves.len(), 2 + 17);
    assert_eq!(
        (moves[0].numbers.as_slice(), moves[0].kind),
        (&[4, 6][..], Hz)
    );
}

/// A refine of one try only measures the file, and one that doesn't render fails.
#[test]
fn one_try_measures_only() {
    let target = rendered("Sound(seconds: 0.2, layers: [Tone(hz: 440)])");
    let text = "Sound(seconds: 0.2, layers: [Tone(hz: 450)])";
    let refined = refine_sound(Path::new("a.sound"), text, &target, 1).expect("refined");
    assert_eq!(
        (refined.text.as_str(), refined.tries, refined.changed),
        (text, 1, 0)
    );
    assert_eq!(refined.before_db, refined.after_db);
    let error = refine_sound(Path::new("a.sound"), "Sound(", &target, 10).expect_err("bad");
    assert_eq!(error.code(), "engine.bad_sound");
}
