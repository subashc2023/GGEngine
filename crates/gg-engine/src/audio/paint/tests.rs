use std::path::Path;

use gg_core::math::libm::{log10f, sinf};

use super::*;

const RATE: u32 = 48_000;

/// `seconds` of a sine of `hz` at `amplitude`, in both ears.
fn sine(hz: f32, amplitude: f32, seconds: f32) -> Vec<Frame> {
    let count = (RATE as f32 * seconds) as usize;
    (0..count)
        .map(|at| {
            let turn = core::f32::consts::TAU * hz * at as f32 / RATE as f32;
            Frame::from_mono(amplitude * sinf(turn))
        })
        .collect()
}

/// The level of `sound`'s left channel at `seconds` and `hz`, in dBFS, as a spectrogram reads it:
/// the loudest bin within a quarter tone.
fn level(sound: &DecodedSound, seconds: f64, hz: f32) -> f32 {
    let fft = Fft::new(N);
    let middle = (seconds * f64::from(RATE)) as usize;
    let frames = &sound.data.frames;
    let mut values: Vec<Bin> = (0..N)
        .map(|at| {
            let frame = (middle + at)
                .checked_sub(N / 2)
                .and_then(|at| frames.get(at));
            (frame.map_or(0.0, |frame| frame.left) * fft.hann[at], 0.0)
        })
        .collect();
    fft.transform(&mut values);
    let bin = |hz: f32| (hz * N as f32 / RATE as f32) as usize;
    let quarter = powf(2.0, 1.0 / 24.0);
    let loudest = (bin(hz / quarter)..=bin(hz * quarter) + 1)
        .map(|at| sqrtf(values[at].0 * values[at].0 + values[at].1 * values[at].1))
        .fold(0.0, f32::max);
    20.0 * log10f((2.0 * loudest / fft.sum).max(1e-9))
}

/// A stroke of `brush` through `points`.
fn stroke(brush: SoundBrush, points: &[(f64, f32)]) -> SoundStroke {
    SoundStroke {
        brush,
        points: points.to_vec(),
    }
}

/// A brush painting at `level_db`, 20 ms and a quarter tone across its middle.
fn painting(level_db: f32) -> SoundBrush {
    SoundBrush {
        seconds: 0.02,
        octaves: 1.0 / 24.0,
        level_db,
        erase: false,
    }
}

/// A line painted over silence sounds as a tone at its level, only where it was painted, and the
/// same each time.
#[test]
fn a_line_painted_over_silence_is_a_tone() {
    let silence = DecodedSound::from_frames(RATE, vec![Frame::ZERO; RATE as usize]);
    let line = [stroke(painting(-20.0), &[(0.3, 1000.0), (0.7, 1000.0)])];
    let painted = silence.painted(&line);
    assert_eq!(painted.data.frames.len(), silence.data.frames.len());
    for seconds in [0.4, 0.5, 0.6] {
        let level = level(&painted, seconds, 1000.0);
        assert!((level + 20.0).abs() < 3.0, "{level} dBFS at {seconds} s");
    }
    for (seconds, hz) in [(0.1, 1000.0), (0.9, 1000.0), (0.5, 4000.0), (0.5, 250.0)] {
        let level = level(&painted, seconds, hz);
        assert!(level < -50.0, "{level} dBFS at {seconds} s and {hz} Hz");
    }
    // Far from the line, not a sample changed.
    let far = |sound: &DecodedSound| sound.data.frames[..9_000].to_vec();
    assert_eq!(far(&painted), far(&silence));
    assert_eq!(painted.data.frames, silence.painted(&line).data.frames);
    // Alike in both ears, as the silence was.
    assert!(
        painted
            .data
            .frames
            .iter()
            .all(|frame| frame.left == frame.right)
    );
}

/// An eraser takes a tone out where it went, leaving the rest of the sound as it was.
#[test]
fn an_eraser_takes_a_tone_out() {
    let tone = DecodedSound::from_frames(RATE, sine(1000.0, 0.5, 1.0));
    let eraser = SoundBrush {
        seconds: 0.05,
        octaves: 1.0 / 6.0,
        level_db: 0.0,
        erase: true,
    };
    let erased = tone.painted(&[stroke(eraser, &[(0.4, 1000.0), (0.6, 1000.0)])]);
    let before = level(&tone, 0.5, 1000.0);
    let after = level(&erased, 0.5, 1000.0);
    assert!(
        before > -7.0 && after < before - 40.0,
        "{before} to {after}"
    );
    let kept = level(&erased, 0.1, 1000.0);
    assert!((kept - before).abs() < 0.1, "{kept} against {before}");
    let near =
        |a: &[Frame], b: &[Frame]| a.iter().zip(b).all(|(a, b)| (a.left - b.left).abs() < 1e-5);
    // Between the frames the eraser reaches and those it doesn't, the sound is as it was, within
    // rounding; and before them, exactly.
    assert!(near(
        &erased.data.frames[..14_000],
        &tone.data.frames[..14_000]
    ));
    assert_eq!(erased.data.frames[..10_000], tone.data.frames[..10_000]);
}

/// Strokes beyond the sound, without points or without a size change nothing, and a sound unlike
/// in its two ears stays so.
#[test]
fn what_paints_nothing() {
    let tone = DecodedSound::from_frames(RATE, sine(440.0, 0.5, 0.5));
    let sizeless = SoundBrush {
        octaves: 0.0,
        ..painting(0.0)
    };
    for strokes in [
        vec![],
        vec![stroke(painting(0.0), &[])],
        vec![stroke(painting(0.0), &[(0.6, 440.0), (0.9, 440.0)])],
        vec![stroke(sizeless, &[(0.2, 440.0)])],
    ] {
        let painted = tone.painted(&strokes);
        assert_eq!(painted.data.frames, tone.data.frames, "{strokes:?}");
    }
    let mut stereo = sine(440.0, 0.5, 0.5);
    for frame in &mut stereo {
        frame.right = -frame.left;
    }
    let stereo = DecodedSound::from_frames(RATE, stereo);
    let painted = stereo.painted(&[stroke(painting(-10.0), &[(0.25, 2000.0)])]);
    let unlike = painted
        .data
        .frames
        .iter()
        .filter(|frame| frame.left != frame.right);
    assert_eq!(unlike.count(), stereo.data.frames.len() - 1);
}

/// A sound's WAV decodes to its frames, within 16 bits' rounding.
#[test]
fn a_sound_writes_as_a_wav() {
    let mut frames = sine(440.0, 0.5, 0.1);
    frames[10].right = 1.5;
    let sound = DecodedSound::from_frames(44_100, frames.clone());
    let decoded = DecodedSound::decode(Path::new("a.wav"), sound.wav()).expect("decoded");
    assert_eq!(
        (decoded.rate(), decoded.data.frames.len()),
        (44_100, frames.len())
    );
    for (got, want) in decoded.data.frames.iter().zip(&frames) {
        let near = |a: f32, b: f32| (a - b.clamp(-1.0, 1.0)).abs() < 1.0 / 32_000.0;
        assert!(near(got.left, want.left) && near(got.right, want.right));
    }
}
