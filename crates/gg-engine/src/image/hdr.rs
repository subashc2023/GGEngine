//! Radiance HDR files (`.hdr`): colors of high dynamic range, such as skies'.
//!
//! A file is lines of text, an empty line, a line that gives its size, and its rows of texels. A
//! texel is 4 bytes: a mantissa each for red, green and blue, then the exponent they share.
//! Radiance's `color.c` gives the forms a row may take:
//!
//! - Texels one after another. Among them, `1 1 1 n` stands for `n` more of the texel before it.
//!   Such marks in a row make one count, 8 bits from each, the lowest first.
//! - For 8 to 32,767 texels: `2 2`, the row's length in 16 bits, the high byte first, then each
//!   channel's values. They come in pieces. A byte `n` over 128 stands for `n - 128` of the value
//!   after it. One up to 128 stands for the `n` values after it.
//!
//! A file can be a stranger's. So nothing in it is taken to fit its row, or to be there.

use gg_core::math::to_half;

use super::{Format, Image, check_size};

/// The format of red, green and blue. The other, `32-bit_rle_xyze`, isn't read.
const FORMAT: &[u8] = b"32-bit_rle_rgbe";

/// Whether `bytes` start with a file's signature: `#?RADIANCE`, or the older `#?RGBE`.
pub(super) fn is_hdr(bytes: &[u8]) -> bool {
    bytes.starts_with(b"#?RADIANCE") || bytes.starts_with(b"#?RGBE")
}

/// A Radiance HDR file, its header read.
pub(super) struct Hdr<'a> {
    pub(super) size: [u32; 2],
    rows: &'a [u8],
}

impl<'a> Hdr<'a> {
    /// Reads a file's header. The error says what's wrong with it.
    ///
    /// Of the header's values only the format matters. An exposure isn't applied, so texels are as
    /// stored.
    pub(super) fn read(bytes: &'a [u8]) -> Result<Self, String> {
        if !is_hdr(bytes) {
            return Err("it doesn't start with Radiance's signature".to_owned());
        }
        let mut rest = bytes;
        let mut line = || -> Result<&[u8], String> {
            let end = rest.iter().position(|&byte| byte == b'\n');
            let (line, after) = rest.split_at(end.ok_or("it ends within its header")?);
            rest = &after[1..];
            Ok(line)
        };
        loop {
            let line = line()?;
            if line.is_empty() {
                break;
            }
            let mut parts = line.splitn(2, |&byte| byte == b'=').map(<[u8]>::trim_ascii);
            if parts.next() == Some(b"FORMAT") && parts.next().is_some_and(|value| value != FORMAT)
            {
                return Err("its format isn't `32-bit_rle_rgbe`".to_owned());
            }
        }
        let size = str::from_utf8(line()?).unwrap_or_default();
        let mut parts = size.split_ascii_whitespace();
        let mut side = |axis| match parts.next() {
            Some(found) if found == axis => parts.next()?.parse().ok(),
            _ => None,
        };
        let (Some(height), Some(width)) = (side("-Y"), side("+X")) else {
            return Err(
                "its size isn't given as `-Y height +X width`, from the top left".to_owned(),
            );
        };
        check_size(width, height)?;
        Ok(Self {
            size: [width, height],
            rows: rest,
        })
    }

    /// The texels in linear 16-bit-float RGBA, alpha 1. The error says what's wrong with a row.
    ///
    /// Each color is clamped to 65,504, the most a 16-bit float holds short of infinity. A sky's
    /// sun disk can exceed it.
    pub(super) fn decoded(&self) -> Result<Image, String> {
        let [width, height] = self.size.map(|side| side as usize);
        // A row takes a texel at least, so a short file doesn't allocate for a tall image.
        if self.rows.len() / 4 < height {
            return Err(format!("it ends before its {height} rows"));
        }
        let mut row = Vec::new();
        row.try_reserve_exact(width)
            .map_err(|_| format!("its row needs {} bytes, more than memory holds", width * 4))?;
        row.resize(width, [0; 4]);
        let mut rest = self.rows;
        // Validate and decode row 0 before allocating the full image buffer so a malformed small
        // file claiming huge dimensions fails without allocating hundreds of megabytes.
        read_row(&mut rest, &mut row).map_err(|problem| format!("its row 0 {problem}"))?;
        let total = width
            .checked_mul(height)
            .and_then(|texels| texels.checked_mul(8))
            .ok_or_else(|| "its dimensions overflow memory".to_owned())?;
        let mut pixels = super::try_zeros(total)?;
        let write_row = |dst: &mut [u8], row: &[[u8; 4]]| {
            for (pixel, &[r, g, b, exponent]) in dst.as_chunks_mut::<8>().0.iter_mut().zip(row) {
                // 2 to the power of `exponent - 136`. Below 10 a color is less than 2^-118, which a
                // 16-bit float holds as 0.
                let scale = f32::from_bits(u32::from(exponent.saturating_sub(9)) << 23);
                let half = |mantissa| to_half((f32::from(mantissa) * scale).min(65504.0));
                *pixel = bytemuck::cast([half(r), half(g), half(b), to_half(1.0)]);
            }
        };
        let mut rows = pixels.chunks_exact_mut(width * 8);
        if let Some(first) = rows.next() {
            write_row(first, &row);
        }
        for (y, dst) in (1..).zip(rows) {
            read_row(&mut rest, &mut row).map_err(|problem| format!("its row {y} {problem}"))?;
            write_row(dst, &row);
        }
        Ok(Image {
            size: self.size,
            pixels,
            format: Format::Rgba16f,
        })
    }
}

/// Reads `row` from the start of `rest`, which it leaves past it. The error says what the row does.
fn read_row(rest: &mut &[u8], row: &mut [[u8; 4]]) -> Result<(), &'static str> {
    const CUT: &str = "is cut short";
    const PAST: &str = "has a run past its end";
    if (8..1 << 15).contains(&row.len())
        && let [2, 2, high @ ..128, low, ref after @ ..] = **rest
    {
        if usize::from(u16::from_be_bytes([high, low])) != row.len() {
            return Err("gives another length than the image's width");
        }
        *rest = after;
        for channel in 0..4 {
            let mut left = &mut row[..];
            while !left.is_empty() {
                let count = usize::from(*rest.split_off_first().ok_or(CUT)?);
                if let Some(count @ 1..) = count.checked_sub(128) {
                    let value = *rest.split_off_first().ok_or(CUT)?;
                    let run = left.split_off_mut(..count).ok_or(PAST)?;
                    run.iter_mut().for_each(|texel| texel[channel] = value);
                } else {
                    let values = rest.split_off(..count).ok_or(CUT)?;
                    let run = left.split_off_mut(..count).ok_or(PAST)?;
                    (run.iter_mut().zip(values)).for_each(|(texel, &value)| texel[channel] = value);
                }
            }
        }
        return Ok(());
    }
    // `times` is what a mark's count is multiplied by: 256 times more for each mark in a row.
    let (mut at, mut times) = (0, 1_usize);
    while at < row.len() {
        let (&texel, after) = rest.split_first_chunk().ok_or(CUT)?;
        *rest = after;
        if let [1, 1, 1, count] = texel {
            let before = *row[..at].last().ok_or("starts with a run of no texel")?;
            let count = usize::from(count).saturating_mul(times);
            times = times.saturating_mul(256);
            let run = row[at..].get_mut(..count).ok_or(PAST)?;
            run.fill(before);
            at += count;
        } else {
            row[at] = texel;
            (at, times) = (at + 1, 1);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use gg_core::math::from_half;
    use gg_core::math::libm::exp2f;

    use super::super::read_hdr;
    use super::super::tests::damage;
    use super::*;

    /// A file of `rows`, `size` texels, with the header most tools write.
    fn hdr(size: [u32; 2], rows: &[u8]) -> Vec<u8> {
        let [width, height] = size;
        let header = format!("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y {height} +X {width}\n");
        [header.as_bytes(), rows].concat()
    }

    fn decode(file: &[u8]) -> Result<Image, String> {
        read_hdr(file.to_vec())?.decoded()
    }

    /// Asserts that `file` decodes to `texels`, each a mantissa a channel and an exponent.
    fn assert_texels(file: &[u8], size: [u32; 2], texels: &[[u8; 4]], what: &str) {
        let image = decode(file).unwrap_or_else(|problem| panic!("{what}: {problem}"));
        assert_eq!(
            (image.size, image.format),
            (size, Format::Rgba16f),
            "{what}"
        );
        let (pixels, _) = image.pixels.as_chunks::<8>();
        assert_eq!(pixels.len(), texels.len(), "{what}");
        for (i, (pixel, &[r, g, b, exponent])) in pixels.iter().zip(texels).enumerate() {
            let scale = match exponent {
                0 => 0.0,
                _ => exp2f(f32::from(exponent) - 136.0),
            };
            let [r, g, b] = [r, g, b].map(|channel| (f32::from(channel) * scale).min(65504.0));
            let (halves, _) = pixel.as_chunks::<2>();
            let got = [0, 1, 2, 3].map(|at| from_half(u16::from_ne_bytes(halves[at])));
            assert_eq!(got, [r, g, b, 1.0], "{what}'s texel {i}");
        }
    }

    /// A row as runs of texels, which Radiance's first files have: a texel, then how many more of
    /// it, 8 bits of the count to a mark, the lowest first.
    fn old_runs(texels: &[[u8; 4]]) -> Vec<u8> {
        let mut row = Vec::new();
        for run in texels.chunk_by(|a, b| a == b) {
            row.extend(run[0]);
            let mut more = run.len() - 1;
            while more > 0 {
                row.extend([1, 1, 1, (more % 256) as u8]);
                more /= 256;
            }
        }
        row
    }

    /// A row as pieces of each channel: runs of `run` values at most, none if 0, and literals of
    /// `literal` at most.
    fn runs(texels: &[[u8; 4]], run: usize, literal: usize) -> Vec<u8> {
        let [high, low] = (texels.len() as u16).to_be_bytes();
        let mut row = vec![2, 2, high, low];
        for channel in 0..4 {
            let values: Vec<u8> = texels.iter().map(|texel| texel[channel]).collect();
            for same in values.chunk_by(|a, b| a == b) {
                let long = run > 0 && same.len() > 2;
                for part in same.chunks(if long { run } else { literal }) {
                    if long {
                        row.extend([128 + part.len() as u8, part[0]]);
                    } else {
                        row.push(part.len() as u8);
                        row.extend(part);
                    }
                }
            }
        }
        row
    }

    /// Texels of runs from 1 to 700 long, of exponents that go from none to past a 16-bit float's.
    fn texels() -> Vec<[u8; 4]> {
        let runs = [
            ([128, 64, 32, 129], 1),
            ([200, 100, 50, 136], 2),
            ([0, 0, 0, 0], 130),
            ([255, 1, 0, 120], 700),
            ([7, 130, 9, 128], 3),
            ([255, 128, 0, 150], 1),
            ([128, 255, 3, 144], 256),
            ([200, 9, 1, 255], 1),
        ];
        let texels = runs.map(|(texel, count)| vec![texel; count]);
        texels.concat()
    }

    /// Rows decode alike however they're encoded: flat, as runs of texels, and as runs and literals
    /// of each channel, of any length. A file may mix them.
    #[test]
    fn rows_decode_alike_in_each_encoding() {
        let texels = texels();
        let width = texels.len() as u32;
        let rows = [
            ("flat", texels.concat()),
            ("runs of texels", old_runs(&texels)),
            ("runs of channels", runs(&texels, 127, 128)),
            ("short runs of channels", runs(&texels, 3, 1)),
            ("literals of channels", runs(&texels, 0, 128)),
        ];
        for (what, row) in &rows {
            assert_texels(&hdr([width, 1], row), [width, 1], &texels, what);
        }
        let mixed = rows.clone().map(|(_, row)| row).concat();
        let size = [width, rows.len() as u32];
        // What's past the last row isn't read.
        let file = [hdr(size, &mixed), b"more".to_vec()].concat();
        assert_texels(
            &file,
            size,
            &texels.repeat(rows.len()),
            "a file that mixes them",
        );
    }

    /// A row's runs decode as its bytes say, written out here by hand.
    #[test]
    fn runs_decode_by_their_bytes() {
        let (a, b) = ([130, 20, 30, 129], [131, 21, 30, 129]);
        // Two marks in a row count as one number, the second's 256 times the first's.
        let old = [&a[..], &b, &[1, 1, 1, 2, 1, 1, 1, 1]].concat();
        let expected = [vec![a], vec![b; 1 + 2 + 256]].concat();
        assert_texels(&hdr([260, 1], &old), [260, 1], &expected, "marks in a row");
        // A texel between them starts the count afresh, and a mark of none counts none.
        let old = [&a[..], &[1, 1, 1, 2], &b, &[1, 1, 1, 0], &b, &[1, 1, 1, 3]].concat();
        let expected = [vec![a; 3], vec![b; 5]].concat();
        assert_texels(&hdr([8, 1], &old), [8, 1], &expected, "marks apart");
        // Red: 3 the same, then 5 literal. Green: literals of none, 1 and 7. Blue and the exponent:
        // a run.
        let channels: &[u8] = &[
            2, 2, 0, 8, 131, 130, 5, 131, 130, 131, 130, 131, 0, 1, 20, 7, 21, 22, 23, 24, 25, 26,
            27, 136, 30, 136, 129,
        ];
        let red = [130, 130, 130, 131, 130, 131, 130, 131];
        let expected: Vec<_> = (red.iter().zip(20..))
            .map(|(&red, green)| [red, green, 30, 129])
            .collect();
        assert_texels(&hdr([8, 1], channels), [8, 1], &expected, "channels");
        // A row under 8 texels has no such runs, so what looks like their start is a texel.
        let narrow = [[2, 2, 0, 129], [130, 20, 30, 129]];
        assert_texels(
            &hdr([2, 1], narrow.as_flattened()),
            [2, 1],
            &narrow,
            "a narrow row",
        );
    }

    /// A row whose runs don't make its texels is refused as it decodes, and so is one cut short.
    #[test]
    fn rows_that_dont_make_their_texels_are_refused() {
        let a = [130, 20, 30, 129];
        let channels = |runs: &[u8]| [&[2, 2, 0, 8], runs].concat();
        let cases: [(&str, Vec<u8>); 12] = [
            ("no row", Vec::new()),
            ("a texel cut short", vec![130, 20]),
            ("too few texels", a.repeat(7)),
            ("a mark before any texel", [[1, 1, 1, 8], a].concat()),
            ("a mark past the row", [a, [1, 1, 1, 8]].concat()),
            (
                "marks past the row",
                [a, [1, 1, 1, 0], [1, 1, 1, 1]].concat(),
            ),
            (
                "more marks than a count has bits",
                [&a[..], &[1, 1, 1, 0].repeat(9), &[1, 1, 1, 1]].concat(),
            ),
            (
                "runs for another length",
                [&[2, 2, 0, 9][..], &[137, 1].repeat(4)].concat(),
            ),
            ("a run past the row", channels(&[137, 1])),
            (
                "a literal past the row",
                channels(&[4, 1, 2, 3, 4, 5, 1, 2, 3, 4, 5]),
            ),
            ("a run cut short", channels(&[136, 1, 136, 1, 136, 1, 136])),
            (
                "a literal cut short",
                channels(&[136, 1, 136, 1, 136, 1, 8, 1, 2]),
            ),
        ];
        for (what, row) in cases {
            let read = read_hdr(hdr([8, 1], &row)).expect("its header, whole");
            assert!(read.decoded().is_err(), "{what}");
        }
    }

    /// Only a header's format and size matter: comments, commands and values of other names don't.
    #[test]
    fn headers_read_as_far_as_they_matter() {
        let texel = [128, 64, 32, 129];
        let good = [
            "#?RADIANCE\n\n-Y 1 +X 1\n",
            "#?RGBE\n\n-Y 1 +X 1\n",
            "#?RGBE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 1\n",
            "#?RADIANCE\n# Made by hand\nSOFTWARE=gg\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 1\n",
            "#?RADIANCE\n\tFORMAT = 32-bit_rle_rgbe \nEXPOSURE=2.0\nEXPOSURE= 0.5\n\n-Y 1 +X 1\n",
            "#?RADIANCE\noconv scene.rad\nrpict -vp 0 0 0\nGAMMA=1\n=\n\n  -Y  1\t+X 1 \n",
            "#?RADIANCE and more\nPIXASPECT=1\nCOLORCORR=1 1 1\nPRIMARIES=0 0\n\n-Y 1 +X 1\n",
        ];
        for header in good {
            let file = [header.as_bytes(), &texel].concat();
            assert_texels(&file, [1, 1], &[texel], header);
        }
        let bad = [
            "#?RADIANCE",
            "#?RADIANCE\n",
            "#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n",
            "#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n",
            "#?RADIANCE\nFORMAT=32-bit_rle_xyze\n\n-Y 1 +X 1\n",
            "#?RGBE\nFORMAT=32-bit_rle_xyze\n\n-Y 1 +X 1\n",
            // Windows' line ends, which Radiance doesn't write.
            "#?RADIANCE\r\nFORMAT=32-bit_rle_rgbe\r\n\r\n-Y 1 +X 1\r\n",
            // Rows from the bottom, or from the right, and columns.
            "#?RADIANCE\n\n+Y 1 +X 1\n",
            "#?RADIANCE\n\n-Y 1 -X 1\n",
            "#?RADIANCE\n\n+X 1 -Y 1\n",
            "#?RADIANCE\n\n-Y 1 +X\n",
            "#?RADIANCE\n\n-Y 1\n",
            "#?RADIANCE\n\n\n",
            "#?RADIANCE\n\n-Y one +X 1\n",
            "#?RADIANCE\n\n-Y -1 +X 1\n",
            "#?RADIANCE\n\n-Y 1 +X 4294967297\n",
            "#?RADIANCE\n\n-Y 4294967295 +X 4294967295\n",
            "#?RADIANCE\n\n-Y 0 +X 1\n",
            "#?RADIANCE\n\n-Y 1 +X 0\n",
            "#?RADIANCE\n\n-Y 8193 +X 1\n",
        ];
        for header in bad {
            assert!(
                read_hdr([header.as_bytes(), &texel].concat()).is_err(),
                "{header}"
            );
        }
    }

    /// A file cut short is refused. One with a byte changed is refused, or decodes to as many
    /// bytes as its size takes. Neither panics.
    #[test]
    fn a_damaged_file_is_refused_or_decodes_by_its_size() {
        let [a, b] = [[130, 20, 30, 129], [131, 21, 30, 129]];
        let texels = [vec![a; 3], vec![b; 6]].concat();
        let rows = [texels.concat(), old_runs(&texels), runs(&texels, 127, 128)];
        let file = hdr([9, 3], &rows.concat());
        damage(&file, |damaged| {
            if let Ok(read) = read_hdr(damaged.to_vec()) {
                let len = read.decoded_len();
                if let Ok(image) = read.decoded() {
                    assert_eq!((damaged.len(), image.pixels.len()), (file.len(), len));
                }
            }
        });
    }

    /// A small HDR claiming 8192x8192 with an invalid first scanline fails on row 0 before
    /// allocating a 512 MiB output buffer.
    #[test]
    fn malformed_tiny_hdr_claiming_large_dimensions_fails_before_allocating() {
        // Enough bytes to clear the `rows.len() / 4 >= height` pre-check, with a bad RLE width on
        // row 0.
        let mut body = vec![0u8; 8192 * 4];
        body[..4].copy_from_slice(&[2, 2, 0, 1]);
        let file = hdr([8192, 8192], &body);
        let read = read_hdr(file).expect("valid header");
        let error = read.decoded().expect_err("bad row 0");
        assert!(error.contains("row 0"), "{error}");
    }
}
