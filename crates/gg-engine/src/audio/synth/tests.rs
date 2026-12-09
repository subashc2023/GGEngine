use std::fs;

use gg_core::math::libm::log10f;

use super::*;
use crate::audio::decode::MAX_SOUND_FRAMES;
use crate::audio::tests::wav;
use crate::dirs::tests::Scratch;

/// The sound file `text` rendered as if read from `path`.
fn rendered_at(path: &Path, text: &str) -> Result<Decoded> {
    render(
        "test",
        path,
        text.as_bytes(),
        &Files::default(),
        MAX_SOUND_FRAMES,
    )
}

/// The sound file `text` rendered, naming no recording.
fn rendered(text: &str) -> Decoded {
    rendered_at(Path::new("test.sound"), text).expect("rendered")
}

/// Why the sound file `text` doesn't render.
fn refused(text: &str) -> String {
    match rendered_at(Path::new("test.sound"), text) {
        Ok(_) => panic!("{text} rendered"),
        Err(error) => {
            assert_eq!(error.code(), "asset.bad_sound");
            error.to_string()
        }
    }
}

/// The left channel of `frames`.
fn left(frames: &[Frame]) -> Vec<f32> {
    frames.iter().map(|frame| frame.left).collect()
}

/// How many times `samples` cross zero, going up.
fn rises(samples: &[f32]) -> usize {
    (samples.windows(2))
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count()
}

/// The root mean square of `samples`.
fn rms(samples: &[f32]) -> f32 {
    let sum: f32 = samples.iter().map(|sample| sample * sample).sum();
    (sum / samples.len() as f32).sqrt()
}

/// A tone renders at its frequency, for its length, at 48 kHz, the same on both channels.
#[test]
fn a_tone_is_its_frequency_for_its_length() {
    for wave in ["Sine", "Triangle", "Saw", "Square"] {
        let sound = rendered(&format!(
            "Sound(seconds: 0.5, layers: [Tone(hz: 440, wave: {wave})])"
        ));
        assert_eq!(sound.data.sample_rate, 48_000);
        assert_eq!(sound.data.frames.len(), 24_000, "{wave}");
        assert_eq!(&*sound.takes, &[24_000]);
        assert_eq!(sound.files, [PathBuf::from("test.sound")]);
        let samples = left(&sound.data.frames);
        assert!(
            (219..=221).contains(&rises(&samples)),
            "{wave}: {}",
            rises(&samples)
        );
        let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!((0.95..1.1).contains(&peak), "{wave}: {peak}");
        assert!(sound.data.frames.iter().all(|f| f.left == f.right));
    }
}

/// The same file renders the same samples, and these numbers: a change here changes every sound
/// file's sound, on every machine alike.
#[test]
fn a_sound_file_renders_alike_everywhere() {
    let text = "Sound(seconds: 0.25, seed: 3, layers: [
        Tone(hz: Curve([(0, 1800), (0.25, 200)]), wave: Saw, level: Envelope(attack: 0.01, decay: 0.2),
             fm: Fm(ratio: 0.5, depth: Range(100, 300)), filter: LowPass(hz: 2000, q: 2)),
        Noise(color: Pink, level: 0.3, pan: -0.5, filter: BandPass(hz: 3000, q: 4)),
        Noise(color: Brown, level: Range(0.1, 0.2), at: 0.1),
    ])";
    let [one, two] = [rendered(text), rendered(text)];
    let bits = |sound: &Decoded| -> Vec<u32> {
        (sound.data.frames.iter())
            .flat_map(|frame| [frame.left.to_bits(), frame.right.to_bits()])
            .collect()
    };
    assert_eq!(bits(&one), bits(&two));
    let digest = bits(&one)
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, &word| {
            (hash ^ u64::from(word)).wrapping_mul(0x0100_0000_01b3)
        });
    assert_eq!(
        digest, 4_973_951_745_324_854_779,
        "the digest of its samples' bits"
    );
}

/// Each take draws its ranges anew, and the takes lie one after another.
#[test]
fn variants_draw_their_ranges_anew() {
    let sound = rendered(
        "Sound(seconds: Range(0.1, 0.2), variants: 3, layers: [Tone(hz: Range(200, 800))])",
    );
    assert_eq!(sound.takes.len(), 3);
    let mut start = 0;
    let mut takes = Vec::new();
    for &end in &*sound.takes {
        let take = left(&sound.data.frames[start..end]);
        assert!((4_800..=9_600).contains(&take.len()), "{}", take.len());
        // Its frequency, from its rises over its length.
        takes.push(rises(&take) as f32 * 48_000.0 / take.len() as f32);
        start = end;
    }
    assert!(
        takes.iter().all(|hz| (190.0..=810.0).contains(hz)),
        "{takes:?}"
    );
    assert!(takes[0] != takes[1] && takes[1] != takes[2], "{takes:?}");
    let again = rendered(
        "Sound(seconds: Range(0.1, 0.2), variants: 1, layers: [Tone(hz: Range(200, 800))])",
    );
    assert_eq!(
        *again.data.frames,
        sound.data.frames[..sound.takes[0]],
        "take 0 draws from the seed itself"
    );
}

/// A curve of frequencies changes evenly in octaves, and one of levels evenly.
#[test]
fn curves_of_frequencies_change_in_octaves() {
    let mut draws = Draws { rng: Rng::new(0) };
    let points = Value::Curve(vec![
        (Number::Fixed(1.0), Number::Fixed(100.0)),
        (Number::Fixed(3.0), Number::Fixed(400.0)),
    ]);
    let mut hz = points.line(&mut draws, 4.0, true, "hz").expect("a line");
    let mut level = points
        .line(&mut draws, 4.0, false, "level")
        .expect("a line");
    let read = |line: &mut Line, times: &[f32]| -> Vec<f32> {
        times.iter().map(|&time| line.at(time)).collect()
    };
    let times = [0.0, 1.0, 2.0, 3.0, 4.0];
    let near = |got: Vec<f32>, wanted: [f32; 5]| {
        let close = got
            .iter()
            .zip(wanted)
            .all(|(got, wanted)| (got - wanted).abs() < 0.01);
        assert!(close, "{got:?}, not {wanted:?}");
    };
    near(read(&mut hz, &times), [100.0, 100.0, 200.0, 400.0, 400.0]);
    near(
        read(&mut level, &times),
        [100.0, 100.0, 250.0, 400.0, 400.0],
    );
}

/// An envelope rises over its attack, holds, decays by 60 dB to its sustain, and releases to 0 at
/// the layer's end.
#[test]
fn an_envelope_rises_decays_and_releases() {
    let mut draws = Draws { rng: Rng::new(0) };
    let envelope = Value::Envelope(Envelope {
        attack: Number::Fixed(0.1),
        hold: Number::Fixed(0.1),
        decay: Some(Number::Fixed(1.0)),
        sustain: Number::Fixed(0.2),
        release: Number::Fixed(0.5),
        peak: Number::Fixed(0.8),
    });
    let mut line = envelope
        .line(&mut draws, 3.0, false, "level")
        .expect("a line");
    let at = |line: &mut Line, time: f32| line.at(time);
    assert!((at(&mut line, 0.05) - 0.4).abs() < 1e-6);
    assert!((at(&mut line, 0.15) - 0.8).abs() < 1e-6);
    // A third of the way down its decay, 20 dB below the way from sustain to peak.
    let third = at(&mut line, 0.2 + 1.0 / 3.0);
    assert!(
        (third - (0.2 + 0.6 * (0.1 - 0.001) / 0.999)).abs() < 1e-4,
        "{third}"
    );
    assert!((at(&mut line, 2.0) - 0.2).abs() < 1e-6);
    assert!(at(&mut line, 2.75) < 0.2 && at(&mut line, 2.75) > 0.0);
    assert_eq!(at(&mut line, 3.0), 0.0);
    let held = Value::Envelope(Envelope {
        attack: Number::Fixed(0.0),
        hold: Number::ZERO,
        decay: None,
        sustain: Number::ZERO,
        release: Number::ZERO,
        peak: Number::Fixed(0.5),
    });
    let mut held = held.line(&mut draws, 3.0, false, "level").expect("a line");
    assert_eq!([at(&mut held, 0.0), at(&mut held, 2.9)], [0.5, 0.5]);
}

/// A low-pass takes a tone above it away, and a high-pass one below it.
#[test]
fn filters_pass_their_side() {
    let level = |text: &str| {
        let sound = rendered(text);
        // Past the filters' first moments.
        rms(&left(&sound.data.frames[4_800..]))
    };
    let open = level("Sound(seconds: 0.5, layers: [Tone(hz: 5000)])");
    assert!(
        (open - core::f32::consts::FRAC_1_SQRT_2).abs() < 0.01,
        "{open}"
    );
    let low = level("Sound(seconds: 0.5, layers: [Tone(hz: 5000, filter: LowPass(hz: 200))])");
    assert!(low < 0.01, "{low}");
    let high = level("Sound(seconds: 0.5, layers: [Tone(hz: 100, filter: HighPass(hz: 4000))])");
    assert!(high < 0.01, "{high}");
    let band =
        level("Sound(seconds: 0.5, layers: [Tone(hz: 1000, filter: BandPass(hz: 1000, q: 5))])");
    assert!((band - open).abs() < 0.02, "{band}");
    // A band passes what's well inside it, each edge 3 dB down, and falls 12 dB an octave
    // outside: 24 dB two octaves away, where a band-pass falls 12.
    let band = |hz: f32| {
        let tone = format!("Tone(hz: {hz}, filter: Band(low: 250, high: 2000))");
        level(&format!("Sound(seconds: 0.5, layers: [{tone}])"))
    };
    let decibels = |level: f32| 20.0 * log10f(level / open);
    assert!(decibels(band(1000.0)) > -0.5, "{}", band(1000.0));
    for hz in [62.5, 8_000.0] {
        let fallen = decibels(band(hz));
        assert!((-27.0..-21.0).contains(&fallen), "{hz} Hz: {fallen} dB");
    }
}

/// Pans and levels: a layer panned left is silent on the right, and halved at 0.5.
#[test]
fn layers_pan_and_mix() {
    let sound = rendered(
        "Sound(seconds: 0.1, level: 0.5, layers: [Tone(hz: 440, pan: -1), Tone(hz: 440, at: 0.05)])",
    );
    let frames = &sound.data.frames;
    assert!(frames[..2_400].iter().all(|frame| frame.right == 0.0));
    let early = rms(&left(&frames[..2_400]));
    assert!(
        (early - 0.5 * core::f32::consts::FRAC_1_SQRT_2).abs() < 0.01,
        "{early}"
    );
    let late: Vec<f32> = frames[2_400..].iter().map(|frame| frame.right).collect();
    assert!((rms(&late) - 0.5 * core::f32::consts::FRAC_1_SQRT_2).abs() < 0.01);
}

/// A recording plays at its own speed whatever its rate, faster at a higher pitch, and ends at its
/// end; it's among the files the sound read.
#[test]
fn recordings_layer_at_their_pitch() {
    let scratch = Scratch::new("synth-recording");
    fs::create_dir_all(scratch.0.join("sounds")).expect("made");
    // A 100 Hz square, 0.1 s long at 24 kHz.
    let samples: Vec<i16> = (0..2_400)
        .map(|at| if at % 240 < 120 { 16_000 } else { -16_000 })
        .collect();
    let mut bytes = wav(&samples);
    bytes[24..28].copy_from_slice(&24_000u32.to_le_bytes());
    bytes[28..32].copy_from_slice(&48_000u32.to_le_bytes());
    fs::write(scratch.0.join("hum.wav"), bytes).expect("written");
    let path = scratch.0.join("sounds/hum.sound");
    let sound = |pitch: f32| {
        let text = format!(
            "Sound(seconds: 0.3, layers: [Recording(file: \"../hum.wav\", pitch: {pitch})])"
        );
        rendered_at(&path, &text).expect("rendered")
    };
    let played = |sound: &Decoded| {
        let samples = left(&sound.data.frames);
        let end = samples
            .iter()
            .rposition(|sample| sample.abs() > 0.1)
            .expect("heard");
        (end as f32 / 48_000.0, rises(&samples))
    };
    let once = sound(1.0);
    assert_eq!(
        once.files,
        [path.clone(), path.parent().unwrap().join("../hum.wav")]
    );
    let (end, cycles) = played(&once);
    assert!(
        (end - 0.1).abs() < 0.002 && (9..=11).contains(&cycles),
        "{end} {cycles}"
    );
    let (end, cycles) = played(&sound(2.0));
    assert!(
        (end - 0.05).abs() < 0.002 && (9..=11).contains(&cycles),
        "{end} {cycles}"
    );
}

/// A sound that loops goes on from its end to its start without a step, as loud there as
/// elsewhere. Tones of whole waves come out as they would alone, and what ends before the sound
/// does plays as it is.
#[test]
fn a_sound_that_loops_meets_its_start() {
    let layers = |layers: &str, loops: bool| {
        let text = format!("Sound(seconds: 2, loops: {loops}, layers: [{layers}])");
        left(&rendered(&text).data.frames)
    };
    let low = "Noise(color: Brown, filter: LowPass(hz: 120), level: 0.8)";
    // The step from the end to the start, over the most between any other two samples.
    let step = |samples: &[f32]| {
        let steps = samples.windows(2).map(|pair| (pair[1] - pair[0]).abs());
        (samples[0] - samples[samples.len() - 1]).abs() / steps.fold(0.0, f32::max)
    };
    let (once, looped) = (layers(low, false), layers(low, true));
    assert!(step(&once) > 2.0, "{}: a seam to hide", step(&once));
    assert!(step(&looped) < 1.0, "{}", step(&looped));
    assert_eq!(looped.len(), 96_000);
    assert_eq!(looped[12_000..], once[12_000..], "past the seam");
    let hiss = layers("Noise(level: 0.5)", true);
    let (seam, rest) = (rms(&hiss[..12_000]), rms(&hiss[12_000..]));
    assert!((seam / rest - 1.0).abs() < 0.03, "{seam} and {rest}");
    let tone = "Tone(hz: 110, level: 0.5)";
    let (once, looped) = (layers(tone, false), layers(tone, true));
    let off = once.iter().zip(&looped).map(|(a, b)| (a - b).abs());
    let off = off.fold(0.0, f32::max);
    assert!(off < 5e-3, "a tone of whole waves, {off} off");
    let crackle = "Noise(at: 0.1, seconds: 0.02)";
    assert_eq!(layers(crackle, true), layers(crackle, false));
    // A delayed layer (`at > 0`) that plays until the sound's end keeps its attack and release
    // ramps and never wraps tail samples into `[0..start)`.
    let delayed = "Tone(hz: 220, at: 0.1, level: Envelope(attack: 0.05, release: 0.05, peak: 0.8))";
    let (delayed_once, delayed_looped) = (layers(delayed, false), layers(delayed, true));
    assert_eq!(delayed_looped, delayed_once);
    let start = 4_800;
    assert!(delayed_looped[..start].iter().all(|&sample| sample == 0.0));
    assert!(delayed_looped[start].abs() < 1e-4, "attack starts at zero");
    assert!(
        delayed_looped[start + 2_400..start + 4_800]
            .iter()
            .any(|sample| sample.abs() > 0.7),
        "reaches peak after attack"
    );
    assert!(
        delayed_looped[delayed_looped.len() - 1].abs() < 5e-3,
        "release ramps down by the end"
    );
}

/// What a sound file can't be says so, naming where.
#[test]
fn a_bad_sound_file_says_why() {
    for (text, why) in [
        (
            "Sound(seconds: 1, layers: [Tone(hz: 440, wav: Saw)])",
            "`wav`",
        ),
        (
            "Sound(seconds: 1, layers: [Tone(hz: Rang(1, 2))])",
            "`Rang`",
        ),
        ("Sound(seconds: 1, layers: [Tone(hz: Range(1))])", "Range"),
        (
            "Sound(seconds: 1, layers: [Tone(hz: 440, at: Curve([(0, 1)]))])",
            "Range(LOW, HIGH)",
        ),
        ("Sound(seconds: 31, layers: [])", "has seconds 31, outside"),
        (
            "Sound(seconds: 1, variants: 17, layers: [])",
            "has 17 variants",
        ),
        (
            "Sound(seconds: 1, layers: [Tone(hz: Curve([(1, 10), (0, 20)]))])",
            "layer 0's hz as a curve whose points aren't in order",
        ),
        (
            "Sound(seconds: 1, layers: [Noise(), Tone(hz: 1, filter: LowPass(hz: 10, q: 0))])",
            "layer 1's filter's q 0",
        ),
        (
            "Sound(seconds: 1, layers: [Tone(hz: inf)])",
            "layer 0's hz inf",
        ),
        (
            "Sound(seconds: 1, layers: [Recording(file: \"missing.wav\")])",
            "recording missing.wav can't be read",
        ),
        (
            "Sound(seconds: 1, layers: [Recording(file: \"other.sound\")])",
            "is a sound file",
        ),
        ("Sound(seconds: 1)", "`layers`"),
    ] {
        let error = refused(text);
        assert!(error.contains(why), "{text}: {error}");
        assert!(error.contains("test.sound"), "{error}");
    }
    let most = render(
        "test",
        Path::new("a.sound"),
        b"Sound(seconds: 1, layers: [])",
        &Files::default(),
        47_999,
    );
    assert!(most.is_err_and(|error| error.to_string().contains("more than 47999 frames")));
}
