//! PNGs for tests' assets.

use std::fs;
use std::io::BufWriter;
use std::path::Path;

/// Writes a `size` RGBA8 PNG to `path`, each pixel `pixel(x, y)`.
pub fn write_png(path: &Path, size: [u32; 2], pixel: impl Fn(u32, u32) -> [u8; 4]) {
    let file = fs::File::create(path).expect("the PNG is made");
    let mut encoder = png::Encoder::new(BufWriter::new(file), size[0], size[1]);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::High);
    let pixels: Vec<u8> = (0..size[1])
        .flat_map(|y| (0..size[0]).map(move |x| (x, y)))
        .flat_map(|(x, y)| pixel(x, y))
        .collect();
    let mut writer = encoder.write_header().expect("the PNG's header is written");
    let written = writer.write_image_data(&pixels);
    written.expect("the PNG's pixels are written");
}
