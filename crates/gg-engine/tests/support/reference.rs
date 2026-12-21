//! Reference images of tests that capture a run: reading PNGs, and comparing with a reference.
//!
//! `GG_UPDATE_REFERENCES=1` writes the pixels as the new reference instead of comparing.

use std::fs::{self, File};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Captured, Client, view::Reader};
use serde_json::json;

use super::png_file;

/// Keeps the embedded view open after its first frame of the requested size.
pub fn view(client: &mut Client, size: [u32; 2], deadline: Duration) -> Reader {
    let mut reader = Reader::create(size[0], size[1]).expect("the view's memory");
    let memory = json!({"memory": reader.name()});
    client.call("view", memory).expect("the view published");
    reader.unlink();
    let start = Instant::now();
    while reader.take().is_none_or(|frame| frame.size != size) {
        assert!(start.elapsed() < deadline, "no frame of size {size:?} came");
        thread::sleep(Duration::from_millis(1));
    }
    reader
}

/// Returns the game's view once all its assets have streamed.
pub fn capture(client: &mut Client, size: [u32; 2]) -> Option<Vec<u8>> {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("view-{}.capture.png", std::process::id()));
    // A missing write must never read back an earlier frame.
    if path.try_exists().expect("the capture directory") {
        fs::remove_file(&path).expect("the old capture removed");
    }
    let captured: Captured = client
        .call_as("capture", json!({"own": true, "path": path}))
        .expect("a capture");
    assert_eq!(captured.path.as_ref(), Some(&path));
    assert_eq!([captured.width, captured.height], size);
    let (actual, pixels) = read_png(&path);
    fs::remove_file(path).expect("the capture removed");
    assert_eq!(actual, size, "the captured PNG's size");
    (!captured.streaming).then_some(pixels)
}

/// A frame still streaming can match by chance and must never become a reference.
pub fn matches_capture(client: &mut Client, name: &str, size: [u32; 2]) -> Result<(), String> {
    let pixels = capture(client, size).ok_or_else(|| format!("{name} is still streaming"))?;
    matches(name, size, &pixels)
}

/// The PNG at `path`: its size, and its pixels as RGBA8.
fn read_png(path: &Path) -> ([u32; 2], Vec<u8>) {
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
fn matches(name: &str, size: [u32; 2], pixels: &[u8]) -> Result<(), String> {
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
