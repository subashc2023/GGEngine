use super::*;

/// A fit's tones and bands read as lines, their numbers where the text writes them, and a
/// number replaced leaves the rest as written.
#[test]
fn a_fits_tones_and_bands_read_as_lines() {
    let text = "// A glide over hiss.
Sound(
    seconds: 0.6,
    layers: [
        Tone(hz: Curve([(0, 300), (0.6, 600)]), level: 0.4), /* (0, 1) */
        Tone(at: 0.2, hz: 1200.5, seconds: 0.3),
        Noise(filter: Band(low: 236.2, high: 595.3), level: Curve([(0, 0.1)])),
        Noise(filter: LowPass(hz: 500)),
        Recording(file: \"a(b.wav\"),
        Tone(at: Range(0, 0.1), hz: 440),
    ],
)";
    let lines = SoundLines::read(text);
    assert_eq!(lines.tones.len(), 2, "{lines:?}");
    let glide = &lines.tones[0];
    assert_eq!((glide.layer, glide.seconds), (0, [0.0, 0.6]));
    let hz: Vec<f32> = glide.points.iter().map(|point| point.hz.value).collect();
    assert_eq!(hz, [300.0, 600.0]);
    let last = glide.points[1].seconds.as_ref().expect("a time");
    assert_eq!(&text[last.at.clone()], "0.6");
    let held = &lines.tones[1];
    assert_eq!((held.layer, held.seconds), (1, [0.2, 0.5]));
    assert_eq!(held.points[0].seconds, None);
    assert_eq!(&text[held.points[0].hz.at.clone()], "1200.5");
    let [band] = lines.bands.as_slice() else {
        panic!("{lines:?}");
    };
    assert_eq!(
        (band.layer, band.low.value, band.high.value),
        (2, 236.2, 595.3)
    );
    let edited = band.high.replaced(text, 800.04, 1);
    assert_eq!(edited, text.replace("high: 595.3", "high: 800"));
    assert_eq!(SoundLines::read(&edited).bands[0].high.value, 800.0);
}

/// What isn't a sound reads as no lines, and nothing reads past its end or nests too deep.
#[test]
fn what_isnt_a_sound_reads_as_none() {
    let deep = "[".repeat(10_000);
    for text in [
        "",
        "Sound(",
        "Sound(seconds: 1, layers: [Tone(hz: ",
        "\"",
        "/* x",
        &deep,
    ] {
        assert_eq!(SoundLines::read(text), SoundLines::default(), "{text}");
    }
    let unclosed = "Sound(seconds: 1, layers: [Tone(hz: 440)";
    assert_eq!(SoundLines::read(unclosed).tones.len(), 1);
}
