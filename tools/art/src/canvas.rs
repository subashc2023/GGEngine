//! The picture `gg art`'s views, comparisons and lineups draw: bands of art on plain grounds, with
//! names and numbers.

use std::path::Path;

use gg_api::Failure;

use crate::codes;
use crate::pixel::Picture;

/// The view's width: what fits a screen, and an image an agent reads whole.
pub(crate) const WIDTH: u32 = 1536;
pub(crate) const GREY: [u8; 3] = [118, 116, 122];
pub(crate) const DARK: [u8; 3] = [30, 28, 44];
pub(crate) const LIGHT: [u8; 3] = [196, 214, 232];

/// A rectangle of a picture, left, top, across and down.
pub(crate) type Rect = [u32; 4];

/// `pixel` over `ground`, opaque.
pub(crate) fn shown([r, g, b, a]: [u8; 4], ground: [u8; 3]) -> [u8; 3] {
    let mix = |top: u8, under: u8| {
        let (top, under, a) = (u32::from(top), u32::from(under), u32::from(a));
        ((top * a + under * (255 - a) + 127) / 255) as u8
    };
    [mix(r, ground[0]), mix(g, ground[1]), mix(b, ground[2])]
}

/// Pixels a letter of [`FONT`] takes across, with the gap after it.
pub(crate) const LETTER: u32 = 6;

/// The letters from space to `z`: five columns each, whose lowest bit is the top of seven rows.
const FONT: [[u8; 5]; 91] = [
    [0x00, 0x00, 0x00, 0x00, 0x00],
    [0x00, 0x00, 0x5f, 0x00, 0x00],
    [0x00, 0x07, 0x00, 0x07, 0x00],
    [0x14, 0x7f, 0x14, 0x7f, 0x14],
    [0x24, 0x2a, 0x7f, 0x2a, 0x12],
    [0x23, 0x13, 0x08, 0x64, 0x62],
    [0x36, 0x49, 0x55, 0x22, 0x50],
    [0x00, 0x05, 0x03, 0x00, 0x00],
    [0x00, 0x1c, 0x22, 0x41, 0x00],
    [0x00, 0x41, 0x22, 0x1c, 0x00],
    [0x14, 0x08, 0x3e, 0x08, 0x14],
    [0x08, 0x08, 0x3e, 0x08, 0x08],
    [0x00, 0x50, 0x30, 0x00, 0x00],
    [0x08, 0x08, 0x08, 0x08, 0x08],
    [0x00, 0x60, 0x60, 0x00, 0x00],
    [0x20, 0x10, 0x08, 0x04, 0x02],
    [0x3e, 0x51, 0x49, 0x45, 0x3e],
    [0x00, 0x42, 0x7f, 0x40, 0x00],
    [0x42, 0x61, 0x51, 0x49, 0x46],
    [0x21, 0x41, 0x45, 0x4b, 0x31],
    [0x18, 0x14, 0x12, 0x7f, 0x10],
    [0x27, 0x45, 0x45, 0x45, 0x39],
    [0x3c, 0x4a, 0x49, 0x49, 0x30],
    [0x01, 0x71, 0x09, 0x05, 0x03],
    [0x36, 0x49, 0x49, 0x49, 0x36],
    [0x06, 0x49, 0x49, 0x29, 0x1e],
    [0x00, 0x36, 0x36, 0x00, 0x00],
    [0x00, 0x56, 0x36, 0x00, 0x00],
    [0x08, 0x14, 0x22, 0x41, 0x00],
    [0x14, 0x14, 0x14, 0x14, 0x14],
    [0x00, 0x41, 0x22, 0x14, 0x08],
    [0x02, 0x01, 0x51, 0x09, 0x06],
    [0x32, 0x49, 0x79, 0x41, 0x3e],
    [0x7e, 0x11, 0x11, 0x11, 0x7e],
    [0x7f, 0x49, 0x49, 0x49, 0x36],
    [0x3e, 0x41, 0x41, 0x41, 0x22],
    [0x7f, 0x41, 0x41, 0x22, 0x1c],
    [0x7f, 0x49, 0x49, 0x49, 0x41],
    [0x7f, 0x09, 0x09, 0x09, 0x01],
    [0x3e, 0x41, 0x49, 0x49, 0x7a],
    [0x7f, 0x08, 0x08, 0x08, 0x7f],
    [0x00, 0x41, 0x7f, 0x41, 0x00],
    [0x20, 0x40, 0x41, 0x3f, 0x01],
    [0x7f, 0x08, 0x14, 0x22, 0x41],
    [0x7f, 0x40, 0x40, 0x40, 0x40],
    [0x7f, 0x02, 0x0c, 0x02, 0x7f],
    [0x7f, 0x04, 0x08, 0x10, 0x7f],
    [0x3e, 0x41, 0x41, 0x41, 0x3e],
    [0x7f, 0x09, 0x09, 0x09, 0x06],
    [0x3e, 0x41, 0x51, 0x21, 0x5e],
    [0x7f, 0x09, 0x19, 0x29, 0x46],
    [0x46, 0x49, 0x49, 0x49, 0x31],
    [0x01, 0x01, 0x7f, 0x01, 0x01],
    [0x3f, 0x40, 0x40, 0x40, 0x3f],
    [0x1f, 0x20, 0x40, 0x20, 0x1f],
    [0x3f, 0x40, 0x38, 0x40, 0x3f],
    [0x63, 0x14, 0x08, 0x14, 0x63],
    [0x07, 0x08, 0x70, 0x08, 0x07],
    [0x61, 0x51, 0x49, 0x45, 0x43],
    [0x00, 0x7f, 0x41, 0x41, 0x00],
    [0x02, 0x04, 0x08, 0x10, 0x20],
    [0x00, 0x41, 0x41, 0x7f, 0x00],
    [0x04, 0x02, 0x01, 0x02, 0x04],
    [0x40, 0x40, 0x40, 0x40, 0x40],
    [0x00, 0x01, 0x02, 0x04, 0x00],
    [0x20, 0x54, 0x54, 0x54, 0x78],
    [0x7f, 0x48, 0x44, 0x44, 0x38],
    [0x38, 0x44, 0x44, 0x44, 0x20],
    [0x38, 0x44, 0x44, 0x48, 0x7f],
    [0x38, 0x54, 0x54, 0x54, 0x18],
    [0x08, 0x7e, 0x09, 0x01, 0x02],
    [0x0c, 0x52, 0x52, 0x52, 0x3e],
    [0x7f, 0x08, 0x04, 0x04, 0x78],
    [0x00, 0x44, 0x7d, 0x40, 0x00],
    [0x20, 0x40, 0x44, 0x3d, 0x00],
    [0x7f, 0x10, 0x28, 0x44, 0x00],
    [0x00, 0x41, 0x7f, 0x40, 0x00],
    [0x7c, 0x04, 0x18, 0x04, 0x78],
    [0x7c, 0x08, 0x04, 0x04, 0x78],
    [0x38, 0x44, 0x44, 0x44, 0x38],
    [0x7c, 0x14, 0x14, 0x14, 0x08],
    [0x08, 0x14, 0x14, 0x18, 0x7c],
    [0x7c, 0x08, 0x04, 0x04, 0x08],
    [0x48, 0x54, 0x54, 0x54, 0x20],
    [0x04, 0x3f, 0x44, 0x40, 0x20],
    [0x3c, 0x40, 0x40, 0x20, 0x7c],
    [0x1c, 0x20, 0x40, 0x20, 0x1c],
    [0x3c, 0x40, 0x30, 0x40, 0x3c],
    [0x44, 0x28, 0x10, 0x28, 0x44],
    [0x0c, 0x50, 0x50, 0x50, 0x3c],
    [0x44, 0x64, 0x54, 0x4c, 0x44],
];

/// The view as it grows, band by band, RGBA8 rows [`WIDTH`] across.
#[derive(Default)]
pub(crate) struct Canvas {
    pub height: u32,
    pub pixels: Vec<u8>,
    /// What each band shows, top to bottom: the pixel it starts at, and its words.
    pub bands: Vec<(u32, String)>,
}

/// The color at `x`, `y` of a rectangle of `size` that [`Canvas::behind`] fills with `picture`, or
/// `None` past the picture.
pub(crate) fn backdrop(picture: &Picture, size: [u32; 2], [x, y]: [u32; 2]) -> Option<[u8; 3]> {
    let ([wide, tall], [across, down]) = (size, picture.size);
    let x = (x < wide.min(across)).then(|| (across - wide.min(across)) / 2 + x)?;
    let y = down.checked_sub(tall.checked_sub(y)?)?;
    let at = ((y * across + x) * 4) as usize;
    let pixel = picture.pixels.get(at..at + 4)?;
    Some(shown([pixel[0], pixel[1], pixel[2], pixel[3]], GREY))
}

impl Canvas {
    /// Adds a band `tall` pixels high of `color`, showing `words`, and returns its top.
    pub(crate) fn band(&mut self, words: String, tall: u32, color: [u8; 3]) -> u32 {
        let top = self.height;
        self.bands.push((top, words));
        // A line between bands.
        self.height += tall + 2;
        let pixels = (self.height * WIDTH) as usize * 4;
        self.pixels.resize(pixels, 255);
        self.fill([0, top, WIDTH, tall], color);
        self.fill([0, top + tall, WIDTH, 2], [0; 3]);
        top
    }

    pub(crate) fn fill(&mut self, [left, top, wide, tall]: Rect, color: [u8; 3]) {
        for y in top..(top + tall).min(self.height) {
            for x in left..(left + wide).min(WIDTH) {
                self.put(x, y, color);
            }
        }
    }

    /// Copies what's drawn at `from` to `to`, its top left.
    pub(crate) fn copy(&mut self, [left, top, wide, tall]: Rect, to: [u32; 2]) {
        let start = |x: u32, y: u32| (y * WIDTH + x) as usize * 4;
        let wide = wide.min(WIDTH - left.max(to[0]).min(WIDTH)) as usize * 4;
        for y in 0..tall.min(self.height - top.max(to[1]).min(self.height)) {
            let from = start(left, top + y);
            (self.pixels).copy_within(from..from + wide, start(to[0], to[1] + y));
        }
    }

    pub(crate) fn put(&mut self, x: u32, y: u32, color: [u8; 3]) {
        let at = (y * WIDTH + x) as usize * 4;
        self.pixels[at..at + 3].copy_from_slice(&color);
    }

    /// Writes `number` with its top left at `at`, 10 pixels high.
    pub(crate) fn number(&mut self, number: u32, [left, top]: [u32; 2]) {
        /// Each digit's rows, 3 bits each, the top row's first.
        const DIGITS: [u16; 10] = [
            0b111_101_101_101_111,
            0b010_110_010_010_111,
            0b111_001_111_100_111,
            0b111_001_111_001_111,
            0b101_101_111_001_001,
            0b111_100_111_001_111,
            0b111_100_111_101_111,
            0b111_001_001_010_010,
            0b111_101_111_101_111,
            0b111_101_111_001_111,
        ];
        for (at, digit) in (0u32..).zip(number.to_string().bytes()) {
            let rows = DIGITS[usize::from(digit - b'0')];
            for bit in (0..15u32).filter(|bit| rows >> (14 - bit) & 1 == 1) {
                let [x, y] = [left + at * 8 + bit % 3 * 2, top + bit / 3 * 2];
                self.fill([x, y, 2, 2], LIGHT);
            }
        }
    }

    /// Writes `words` in `color` with their top left at `at`, each letter 7 pixels high times
    /// `size`. Returns how far they reach across. What the font lacks shows as a box.
    pub(crate) fn words(
        &mut self,
        words: &str,
        [left, top]: [u32; 2],
        size: u32,
        color: [u8; 3],
    ) -> u32 {
        for (at, letter) in (0u32..).zip(words.chars()) {
            let columns = usize::try_from(u32::from(letter).wrapping_sub(32))
                .ok()
                .and_then(|place| FONT.get(place))
                .unwrap_or(&[0x7f, 0x41, 0x41, 0x41, 0x7f]);
            for (across, column) in (0u32..).zip(columns) {
                for down in (0..7).filter(|down| column >> down & 1 == 1) {
                    let x = left + (at * LETTER + across) * size;
                    self.fill([x, top + down * size, size, size], color);
                }
            }
        }
        words.chars().count() as u32 * LETTER * size
    }

    /// Writes it as a PNG at `out`, whose folder it makes. Returns its size.
    ///
    /// # Errors
    ///
    /// - `view.bad`: the folder can't be made.
    /// - `pixel.write`: the picture can't be written.
    pub(crate) fn write(self, out: &Path) -> Result<[u32; 2], Failure> {
        if let Some(folder) = out.parent() {
            std::fs::create_dir_all(folder).map_err(|error| {
                let message = format!("can't make {}: {error}", folder.display());
                Failure::new(codes::VIEW_BAD, message)
            })?;
        }
        let picture = Picture {
            size: [WIDTH, self.height],
            pixels: self.pixels,
        };
        picture.write(out)?;
        Ok(picture.size)
    }

    /// Fills `rect` with the middle of `picture`, from its bottom up.
    pub(crate) fn behind(&mut self, picture: &Picture, [left, top, wide, tall]: Rect) {
        for (x, y) in (0..tall).flat_map(|y| (0..wide).map(move |x| (x, y))) {
            if let Some(color) = backdrop(picture, [wide, tall], [x, y]) {
                self.put(left + x, top + y, color);
            }
        }
    }

    /// Draws `rect` of `picture` with its top left at `at`, `scale` times its size: enlarged by
    /// whole pixels, shrunk by averaging, as a filtered sprite is.
    pub(crate) fn draw(
        &mut self,
        picture: &Picture,
        rect: Rect,
        [left, top]: [u32; 2],
        scale: f32,
    ) {
        let [from_x, from_y, wide, tall] = rect;
        let sized = |side: u32| (side as f32 * scale).ceil() as u32;
        for y in 0..sized(tall) {
            for x in 0..sized(wide) {
                let (to_x, to_y) = (left + x, top + y);
                if to_x >= WIDTH || to_y >= self.height {
                    continue;
                }
                let span = |at: u32, most: u32| {
                    let from = ((at as f32 / scale) as u32).min(most - 1);
                    let to = (((at + 1) as f32 / scale).ceil() as u32).clamp(from + 1, most);
                    match scale < 1.0 {
                        true => from..to,
                        false => from..from + 1,
                    }
                };
                let (mut sum, mut cover, mut count) = ([0u32; 3], 0u32, 0u32);
                for sy in span(y, tall) {
                    for sx in span(x, wide) {
                        let at = (((from_y + sy) * picture.size[0] + from_x + sx) * 4) as usize;
                        let pixel = &picture.pixels[at..at + 4];
                        let alpha = u32::from(pixel[3]);
                        for (sum, &channel) in sum.iter_mut().zip(pixel) {
                            *sum += u32::from(channel) * alpha;
                        }
                        cover += alpha;
                        count += 1;
                    }
                }
                if cover == 0 {
                    continue;
                }
                let [r, g, b] = sum.map(|sum| (sum / cover) as u8);
                let at = (to_y * WIDTH + to_x) as usize * 4;
                let under = [self.pixels[at], self.pixels[at + 1], self.pixels[at + 2]];
                self.put(to_x, to_y, shown([r, g, b, (cover / count) as u8], under));
            }
        }
    }
}
