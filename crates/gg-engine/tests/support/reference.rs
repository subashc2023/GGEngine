//! Reference images of tests that capture a run: reading PNGs, and comparing with a reference.
//!
//! `GG_UPDATE_REFERENCES=1` writes the pixels as the new reference instead of comparing.

use std::fs::{self, File};
use std::path::Path;

use super::png_file;

/// The PNG at `path`: its size, and its pixels as RGBA8.
pub fn read_png(path: &Path) -> ([u32; 2], Vec<u8>) {
    let file = File::open(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().expect("a PNG");
    let mut pixels = vec![0; reader.output_buffer_size().expect("a size")];
    let info = reader.next_frame(&mut pixels).expect("its pixels");
    pixels.truncate(info.buffer_size());
    ([info.width, info.height], pixels)
}

/// Compares RGBA8 `pixels` with the reference image `name`, allowing for GPU differences.
///
/// # Panics
///
/// - If they don't [match](matches).
#[allow(dead_code, reason = "each test uses one of the two")]
pub fn compare(name: &str, size: [u32; 2], pixels: &[u8]) {
    if let Err(why) = matches(name, size, pixels) {
        panic!("{why}");
    }
}

/// Whether RGBA8 `pixels` are the reference image `name`, or why not.
///
/// The differences allowed are in rasterizing and filtering, like the renderer's GPU tests allow.
/// A pixel matches if no channel is off by more than 16. Up to one pixel in a hundred may not
/// match. A mismatch writes the pixels beside the test's directory.
pub fn matches(name: &str, size: [u32; 2], pixels: &[u8]) -> Result<(), String> {
    let count = size[0] as usize * size[1] as usize;
    assert_eq!(pixels.len(), count * 4, "{name}'s captured RGBA bytes");
    let reference = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/references")
        .join(format!("{name}.png"));
    if updates() {
        fs::create_dir_all(reference.parent().expect("a folder")).expect("made");
        png_file::write_png(&reference, size, |x, y| {
            let at = ((y * size[0] + x) * 4) as usize;
            pixels[at..at + 4].try_into().expect("a pixel")
        });
        println!("wrote {}", reference.display());
        return Ok(());
    }
    let (reference_size, expected) = read_png(&reference);
    assert_eq!(
        reference_size, size,
        "{name}'s reference is a different size"
    );
    assert_eq!(expected.len(), count * 4, "{name}'s reference RGBA bytes");
    let mismatched = (pixels.as_chunks::<4>().0.iter())
        .zip(expected.as_chunks::<4>().0)
        .filter(|(got, want)| got.iter().zip(*want).any(|(&a, &b)| a.abs_diff(b) > 16))
        .count();
    let allowed = count / 100;
    if mismatched <= allowed {
        return Ok(());
    }
    let actual = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}.actual.png", std::process::id()));
    png_file::write_png(&actual, size, |x, y| {
        let at = ((y * size[0] + x) * 4) as usize;
        pixels[at..at + 4].try_into().expect("a pixel")
    });
    Err(format!(
        "{mismatched} pixels differ from {name}'s reference, more than the {allowed} allowed; the \
         output is at {}",
        actual.display()
    ))
}

/// Whether the references are to be written, not compared with.
pub fn updates() -> bool {
    std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1")
}
