use std::path::Path;

use super::*;

/// The sound file `text` rendered, take 0.
fn rendered(text: &str) -> DecodedSound {
    DecodedSound::decode(Path::new("target.sound"), text.as_bytes().to_vec()).expect("rendered")
}

/// How far `sound` is from `target`: their spectrograms' mean difference, in dB.
fn apart(sound: &DecodedSound, target: &DecodedSound) -> f32 {
    let span = sound.shared(target);
    sound.compare(target, [256, 128], span).compared.distance_db
}

/// How far `fit` renders from `target`.
fn distance(fit: &SoundFit, target: &DecodedSound) -> f32 {
    apart(&rendered(&fit.text), target)
}

/// How far two takes of sound file `text` are, one drawn from another seed: as near as a fit of
/// its noise can come.
fn takes_apart(text: &str) -> f32 {
    let other = rendered(&text.replacen("Sound(", "Sound(seed: 7, ", 1));
    apart(&other, &rendered(text))
}

/// A steady sine fits as one tone at its pitch, in a few points, and sounds like it.
#[test]
fn a_sine_fits_as_one_tone() {
    let target = rendered(
        "Sound(seconds: 0.5, layers: [
            Tone(hz: 440, level: Envelope(attack: 0.02, peak: 0.5, release: 0.02)),
        ])",
    );
    let fit = target.fit(8, 4, "sine.sound").expect("fitted");
    // A band of noise may hold the spread of the release's corner.
    assert!(fit.tones == 1 && fit.bands <= 1, "{}", fit.text);
    assert!(
        fit.text
            .starts_with("// Fitted from sine.sound: 1 tone and")
    );
    let hz = fit
        .text
        .lines()
        .find(|line| line.contains("hz:"))
        .expect("a pitch");
    assert!(hz.contains("440"), "{hz}");
    assert!(fit.text.lines().count() < 20, "{}", fit.text);
    // What's left is the faint spread of the release's corner, 60 dB and more down.
    let distance = distance(&fit, &target);
    assert!(distance < 3.5, "{distance} dB from the sine\n{}", fit.text);
}

/// A sound of glides over band-passed noise fits as its glides and noise, as near it as another
/// take of it, and nearer than either alone.
#[test]
fn glides_over_noise_fit_as_tones_and_noise() {
    let text = "Sound(seconds: 0.6, layers: [
        Tone(hz: Curve([(0, 300), (0.6, 600)]), level: Envelope(attack: 0.01, peak: 0.4)),
        Tone(at: 0.2, hz: Curve([(0, 2000), (0.3, 1200)]), level: 0.2, seconds: 0.3),
        Noise(level: 0.3, filter: BandPass(hz: 5000, q: 1)),
    ])";
    let target = rendered(text);
    let fit = target.fit(8, 6, "glides.sound").expect("fitted");
    assert_eq!(fit.tones, 2, "{}", fit.text);
    assert!(fit.bands >= 1, "{}", fit.text);
    let tones_only = target.fit(8, 0, "glides.sound").expect("fitted");
    let noise_only = target.fit(0, 6, "glides.sound").expect("fitted");
    let [both, tones, noise] = [&fit, &tones_only, &noise_only].map(|fit| distance(fit, &target));
    let floor = takes_apart(text);
    // The fit's noise is another take, and its tones lose some 20 ms either way to the window.
    assert!(
        both < floor + 1.5,
        "{both} dB, another take {floor}\n{}",
        fit.text
    );
    assert!(
        both < tones && both < noise,
        "{both} against {tones} and {noise}"
    );
}

/// Noise alone fits as noise: as loud as it, and as near it as another take of it. It's above
/// 94 Hz, where the fit's noise starts.
#[test]
fn noise_fits_as_bands() {
    let text = "Sound(seconds: 0.5, layers: [
        Noise(color: Pink, level: 0.5, filter: HighPass(hz: 300)),
    ])";
    let target = rendered(text);
    let fit = target.fit(8, 6, "hiss.sound").expect("fitted");
    assert_eq!(fit.tones, 0, "{}", fit.text);
    assert!(fit.bands >= 4, "{}", fit.text);
    let fitted = rendered(&fit.text);
    let [ours, theirs] = [&fitted, &target].map(|sound| sound.draw([64, 64], sound.whole()));
    let level = (ours.facts.rms_db - theirs.facts.rms_db).abs();
    assert!(level < 1.0, "{level} dB louder or quieter\n{}", fit.text);
    let distance = distance(&fit, &target);
    let floor = takes_apart(text);
    assert!(
        distance < floor + 0.25,
        "{distance} dB, another take {floor}\n{}",
        fit.text
    );
}

/// Silence fits as a sound file of no layers, as long, and the same recording fits the same.
#[test]
fn silence_fits_empty_and_fits_alike() {
    let target = rendered("Sound(seconds: 0.25, layers: [])");
    let fit = target.fit(8, 6, "quiet.wav").expect("fitted");
    assert_eq!((fit.tones, fit.bands), (0, 0));
    let fitted = rendered(&fit.text);
    assert_eq!(fitted.seconds(), target.seconds());
    let chord = rendered("Sound(seconds: 0.3, layers: [Tone(hz: 220), Tone(hz: 330)])");
    assert_eq!(
        chord.fit(4, 4, "a").expect("fitted"),
        chord.fit(4, 4, "a").expect("fitted")
    );
}

/// A recording longer than a sound file may be doesn't fit.
#[test]
fn a_recording_past_30_seconds_does_not_fit() {
    let mut longer = rendered("Sound(seconds: 30, layers: [])");
    let mut frames = longer.data.frames.to_vec();
    frames.extend(vec![kira::Frame::ZERO; 48]);
    longer.data.frames = frames.into();
    let error = longer.fit(1, 1, "long.wav").expect_err("too long");
    assert_eq!(error.code(), "engine.bad_sound");
    assert!(error.to_string().contains("long.wav"), "{error}");
}

/// A curve keeps its ends and the points it bends at, and drops those it passes through as a
/// sound file's curve would: amplitudes evenly, frequencies evenly in octaves.
#[test]
fn curves_keep_their_bends() {
    let peaked: Vec<(f32, f32)> = (0..=20)
        .map(|at| (at as f32, 1.0 + 10.0 - (at as f32 - 10.0).abs()))
        .collect();
    let kept = simplified(&peaked, Between::Amplitudes { floor_db: -90.0 }, 0.1);
    assert_eq!(kept, [(0.0, 1.0), (10.0, 11.0), (20.0, 1.0)]);
    // Evenly in octaves, a glide is its ends; read evenly, it would bow by a semitone and more.
    let glide: Vec<(f32, f32)> = (0..=20)
        .map(|at| (at as f32, 100.0 * powf(2.0, at as f32 / 10.0)))
        .collect();
    assert_eq!(simplified(&glide, Between::Octaves, 1.0).len(), 2);
    assert!(simplified(&glide, Between::Amplitudes { floor_db: -90.0 }, 1.0).len() > 2);
    assert_eq!(simplified(&glide[..2], Between::Octaves, 1.0), glide[..2]);
}

/// Numbers are written short.
#[test]
fn numbers_are_written_short() {
    assert_eq!(number(440.04, 1), "440");
    assert_eq!(number(0.25, 4), "0.25");
    assert_eq!(number(-0.00001, 3), "0");
    assert_eq!(significant(0.000_123_456), "0.0001235");
    assert_eq!(significant(12.345_6), "12.35");
    assert_eq!(significant(0.0), "0");
}

/// A fit may have as many layers as a sound file holds, as the tool API says.
#[test]
fn a_fit_has_a_sound_files_layers_at_most() {
    assert_eq!(gg_api::MOST_FIT_LAYERS as usize, MOST_LAYERS);
}
