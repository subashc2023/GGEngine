//! The render lab's arithmetic: how far the realtime raster's light is from the path tracer's.
//!
//! `gg render-lab` captures both as linear light and asks here. This crate owns:
//!
//! - the [scores](mod@score) of a view, over blocks of pixels in linear light;
//! - what its [surfaces](surface) are, and their scores: patches, flicker and crawl;
//! - its [sparks], the lone bright pixels that blocks hide;
//! - the scores of a view as it's [played]: cut to, moving, and in a world that moves;
//! - [FLIP](flip), the difference a person would see between the two as shown;
//! - how the engine [shows](show) light, the map of where realtime is off, and their PNGs;
//! - the [file](table) of a lab's scenes, and of the scores a change is held to;
//! - whether light [traced] is whole, and light kept still good;
//! - the [page] that shows them.
//!
//! It's a crate of its own so that development builds, as `cargo gg`'s, can optimize it.

pub mod flip;
pub mod page;
pub mod played;
pub mod score;
pub mod show;
pub mod sparks;
pub mod surface;
pub mod table;
pub mod traced;

pub use gg_api::pfm::Image;
pub use score::{Scores, score, score_part, score_things};
pub use surface::Surfaces;

/// Reads a PFM file's bytes, or says what's wrong with it.
pub fn read(bytes: &[u8]) -> Result<Image, String> {
    gg_api::pfm::decode(bytes)
}

/// The sum of `images`, all of one size, each times its share: a part of a view's light, which
/// noise can take below 0.
///
/// # Panics
///
/// - `images` is empty.
pub fn mixed(images: &[(f32, &Image)]) -> Image {
    let size = images[0].1.size;
    let mut pixels = vec![[0.0; 3]; images[0].1.pixels.len()];
    for (share, image) in images {
        let channels = pixels.as_flattened_mut().iter_mut();
        for (sum, light) in channels.zip(image.pixels.as_flattened()) {
            *sum += share * light;
        }
    }
    Image { size, pixels }
}

/// Blackens `light` where each of `surfaces` is black: where they say nothing was drawn.
pub fn blackened(light: &mut Image, surfaces: &[Image]) {
    for (at, pixel) in light.pixels.iter_mut().enumerate() {
        if surfaces.iter().all(|shown| shown.pixels[at] == [0.0; 3]) {
            *pixel = [0.0; 3];
        }
    }
}

/// Calls `row` with each row of `out` and its index, on as many threads as the machine runs.
///
/// `out` holds rows of `width` items.
fn each_row<T: Send>(out: &mut [T], width: usize, row: impl Fn(usize, &mut [T]) + Sync) {
    let height = out.len() / width.max(1);
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let share = height.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (part, rows) in out.chunks_mut(share * width.max(1)).enumerate() {
            let row = &row;
            scope.spawn(move || {
                for (at, out) in rows.chunks_mut(width.max(1)).enumerate() {
                    row(part * share + at, out);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(pixels: &[f32]) -> Image {
        Image {
            size: [pixels.len() as u32, 1],
            pixels: pixels.iter().map(|&of| [of, 2.0 * of, 0.0]).collect(),
        }
    }

    #[test]
    fn parts_add_and_take_away() {
        let left = mixed(&[(1.0, &of(&[3.0])), (-1.0, &of(&[1.0])), (-2.0, &of(&[2.0]))]);
        assert_eq!(left.pixels, [[-2.0, -4.0, 0.0]]);
    }

    #[test]
    fn what_no_surface_covers_is_black() {
        let mut light = of(&[1.0, 1.0, 1.0]);
        blackened(&mut light, &[of(&[0.0, 0.5, 0.0]), of(&[0.0, 0.0, 0.5])]);
        assert_eq!(light, of(&[0.0, 1.0, 1.0]));
    }

    /// Each row is given once, by its own index, however the threads share them.
    #[test]
    fn rows_keep_their_places() {
        let mut out = vec![0; 7 * 101];
        each_row(&mut out, 7, |y, row| row.fill(y));
        assert!(out.iter().enumerate().all(|(at, &y)| y == at / 7));
    }
}
