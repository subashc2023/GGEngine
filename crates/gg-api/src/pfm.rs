//! PFM images: linear RGB in 32-bit floats, as [`capture`](crate::Capture) writes a view's light.
//!
//! The format is Paul Debevec's: a line `PF`, one of the width and height, one of a scale, whose
//! sign says the bytes' order, then rows of three floats a pixel, the bottom row first. This
//! module holds pixels top row first, as PNGs do. It writes little-endian floats at a scale of 1,
//! and reads either order.

/// An image of linear RGB, top row first.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub size: [u32; 2],
    /// `size`'s width times its height of them.
    pub pixels: Vec<[f32; 3]>,
}

/// The most pixels [`decode`] takes: 16,384 by 16,384.
const MOST_PIXELS: usize = 1 << 28;

/// `image` as a PFM file.
///
/// # Panics
///
/// - `image` holds another number of pixels than its size.
pub fn encode(image: &Image) -> Vec<u8> {
    let [width, height] = image.size;
    assert_eq!(
        image.pixels.len(),
        width as usize * height as usize,
        "an image of its size"
    );
    let mut bytes = format!("PF\n{width} {height}\n-1.0\n").into_bytes();
    bytes.reserve(image.pixels.len() * 12);
    for row in image.pixels.chunks(width.max(1) as usize).rev() {
        bytes.extend(row.as_flattened().iter().flat_map(|of| of.to_le_bytes()));
    }
    bytes
}

/// The image of a PFM file of RGB, or what's wrong with it.
///
/// It inlines, so a caller that development builds optimize, as gg-lab, reads fast.
#[inline]
pub fn decode(bytes: &[u8]) -> Result<Image, String> {
    // The fourth part is the pixels, whose bytes may hold newlines.
    let mut parts = bytes.splitn(4, |&byte| byte == b'\n');
    let mut line = || {
        let line = parts.next().and_then(|line| str::from_utf8(line).ok());
        line.map(str::trim)
            .ok_or_else(|| "its header is cut short".to_owned())
    };
    let kind = line()?;
    if kind != "PF" {
        return Err(format!("it starts with `{kind}`, not a PFM of RGB's `PF`"));
    }
    let sides = line()?;
    let mut numbers = sides.split_whitespace().map(str::parse::<u32>);
    let (Some(Ok(width)), Some(Ok(height)), None) =
        (numbers.next(), numbers.next(), numbers.next())
    else {
        return Err(format!("its size reads `{sides}`"));
    };
    let scale = line()?;
    let scale: f32 = (scale.parse().ok())
        .filter(|scale: &f32| scale.is_finite() && *scale != 0.0)
        .ok_or_else(|| format!("its scale reads `{scale}`"))?;
    let data = parts.next().unwrap_or_default();
    let count = (width as usize)
        .checked_mul(height as usize)
        .filter(|&count| count <= MOST_PIXELS)
        .ok_or_else(|| format!("{width}x{height} pixels are too many"))?;
    let (floats, rest) = data.as_chunks::<12>();
    if floats.len() != count || !rest.is_empty() {
        let held = data.len();
        return Err(format!(
            "it holds {held} bytes of pixels, not the {} of {width}x{height}",
            count * 12
        ));
    }
    let float = |bytes: [u8; 4]| match scale < 0.0 {
        true => f32::from_le_bytes(bytes),
        false => f32::from_be_bytes(bytes),
    };
    let rows = floats.chunks(width.max(1) as usize).rev();
    let pixels = rows
        .flatten()
        .map(|&[a, b, c, d, e, f, g, h, i, j, k, l]| {
            [[a, b, c, d], [e, f, g, h], [i, j, k, l]].map(float)
        })
        .collect();
    Ok(Image {
        size: [width, height],
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image reads back as it was written, its rows from the bottom in the file, and a file of
    /// big-endian floats reads alike.
    #[test]
    fn images_read_back_as_written() {
        let image = Image {
            size: [2, 2],
            pixels: vec![
                [1.0, 2.0, 3.0],
                [4.0, 5.0, 6.0],
                [70_000.0, 0.0, 1e-7],
                [-1.0, 0.5, f32::MAX],
            ],
        };
        let bytes = encode(&image);
        let header = b"PF\n2 2\n-1.0\n";
        assert_eq!(&bytes[..header.len()], header);
        // The bottom row comes first.
        assert_eq!(
            &bytes[header.len()..header.len() + 4],
            &70_000.0_f32.to_le_bytes()
        );
        assert_eq!(decode(&bytes).as_ref(), Ok(&image));

        let mut big = b"PF\n2 2\n1.0\n".to_vec();
        for four in bytes[header.len()..].chunks(4) {
            big.extend(four.iter().rev());
        }
        assert_eq!(decode(&big), Ok(image));
    }

    #[test]
    fn broken_files_are_refused() {
        let whole = encode(&Image {
            size: [1, 1],
            pixels: vec![[0.0; 3]],
        });
        for (bytes, says) in [
            (&b""[..], "starts with"),
            (b"Pf\n1 1\n-1\n", "starts with `Pf`"),
            (b"PF\n1\n-1\n", "size reads `1`"),
            (b"PF\n1 1\n0\n", "scale reads `0`"),
            (b"PF\n1 1", "cut short"),
            (b"PF\n4294967295 4294967295\n-1\n", "too many"),
            (&whole[..whole.len() - 1], "holds 11 bytes"),
        ] {
            let refused = decode(bytes).expect_err("a broken file");
            assert!(refused.contains(says), "{refused}");
        }
    }
}
