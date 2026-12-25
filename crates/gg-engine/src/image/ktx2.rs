//! The KTX2 files a game's package holds its textures in.
//!
//! The reader takes what `tools/cook` writes through ctt: one 2D image, of a [`Compressed`] format
//! or of sRGB-encoded RGBA8, each level plain or supercompressed by zstd. Khronos's KTX File Format
//! Specification, version 2.0, gives the layout, every number little-endian:
//!
//! ```text
//! header   80 bytes: the identifier, 12 bytes; Vulkan's number for the format, the size of its
//!          type, the width, height, depth, layers, faces, levels and supercompression, 32 bits
//!          each; and where the sections that follow the index are
//! index    24 bytes a level, the largest level first: its offset from the file's start, its length
//!          there, and its length decompressed
//! sections the format described for other tools, never read; and keys with values, of which only a
//!          sky's sun is read ([`with_sun`])
//! data     the levels'
//! ```
//!
//! A file can be a stranger's. So every length is checked against the texture's size, and every
//! place against the file, before anything is allocated for pixels.

use gg_renderer::{SkySunData, mip_sizes};

use super::{Compressed, Format, Image, blocks, check_size, texels};

const IDENTIFIER: &[u8; 12] = b"\xabKTX 20\xbb\r\n\x1a\n";
const HEADER: usize = 80;
const LEVEL: usize = 24;

/// Vulkan's numbers for UNORM and sRGB-encoded RGBA8.
const RGBA8_UNORM: u32 = 37;
const RGBA8_SRGB: u32 = 43;

/// The key of a sky's sun. Keys come in their order, and it's before ctt's own.
const SUN: &[u8] = b"GGsun\0";
/// Where the header says where the format's description starts and how long it is, then the same of
/// the keys.
const DESCRIPTION: usize = 48;
const KEYS: usize = 56;

/// The `u32` at `at` in `file`'s header.
fn number(file: &[u8; HEADER], at: usize) -> u32 {
    u32::from_le_bytes(file[at..at + 4].try_into().expect("4 bytes"))
}

/// `file`, a sky's KTX2 as `tools/cook` compresses it, with `sun` for [`sun`] to read: the sun of
/// the sky's texels before they were compressed.
///
/// A BC6H block's texels lie on a line or two of color, so its few brightest take one hue, and the
/// sun is those texels: found in blocks, the showcase's sky's comes out 12% short of blue.
///
/// # Panics
///
/// - If `file` isn't KTX2.
pub fn with_sun(file: &[u8], sun: Option<SkySunData>) -> Vec<u8> {
    let header = file.first_chunk::<HEADER>().expect("a KTX2's header");
    let value = sun.map(|sun| sun.to_bytes());
    let value = value.as_ref().map_or(&[][..], |value| value);
    let mut entry = ((SUN.len() + value.len()) as u32).to_le_bytes().to_vec();
    entry.extend([SUN, value].concat());
    entry.resize(entry.len().next_multiple_of(4), 0);
    let keys = match number(header, KEYS) {
        0 => number(header, DESCRIPTION) + number(header, DESCRIPTION + 4),
        keys => keys,
    };
    let (before, after) = file.split_at(keys as usize);
    let mut kept = [before, &entry, after].concat();
    let length = number(header, KEYS + 4) + entry.len() as u32;
    kept[KEYS..KEYS + 4].copy_from_slice(&keys.to_le_bytes());
    kept[KEYS + 4..KEYS + 8].copy_from_slice(&length.to_le_bytes());
    // The levels' data moved. Supercompressed, as the cooker's is, it needs no alignment.
    let levels = number(header, 40) as usize;
    let (index, _) = kept[HEADER..].as_chunks_mut::<LEVEL>();
    for level in &mut index[..levels] {
        let (offset, _) = level.split_first_chunk_mut::<8>().expect("an offset");
        *offset = (u64::from_le_bytes(*offset) + entry.len() as u64).to_le_bytes();
    }
    kept
}

/// The sun [`with_sun`] put in a sky's `file`: `Some(None)` where the sky has none, and `None` where
/// the file doesn't say, or says what no sky's is.
pub fn sun(file: &[u8]) -> Option<Option<SkySunData>> {
    let header = file.first_chunk::<HEADER>()?;
    let mut keys =
        (file.get(number(header, KEYS) as usize..)?).get(..number(header, KEYS + 4) as usize)?;
    while let Some((length, rest)) = keys.split_first_chunk::<4>() {
        let length = u32::from_le_bytes(*length) as usize;
        if let Some(value) = rest.get(..length)?.strip_prefix(SUN) {
            return match value {
                [] => Some(None),
                value => SkySunData::from_bytes(value.try_into().ok()?).map(Some),
            };
        }
        keys = rest.get(length.next_multiple_of(4)..)?;
    }
    None
}

impl Compressed {
    const ALL: [Self; 4] = [Self::Bc7Srgb, Self::Bc7Unorm, Self::Bc5, Self::Bc6h];

    /// Vulkan's number for the format.
    pub(crate) fn vulkan(self) -> u32 {
        match self {
            Self::Bc5 => 141,
            Self::Bc6h => 143,
            Self::Bc7Unorm => 145,
            Self::Bc7Srgb => 146,
        }
    }
}

/// A KTX2 file, its header and index read and checked.
pub(super) struct Ktx2<'a> {
    pub(super) size: [u32; 2],
    /// `None` for RGBA8.
    compressed: Option<Compressed>,
    zstd: bool,
    /// What the file holds of each level, and the level's length decompressed, the largest first.
    levels: Vec<(&'a [u8], usize)>,
}

impl<'a> Ktx2<'a> {
    /// Reads a file's header and index. The error says what's wrong with it.
    pub(super) fn read(bytes: &'a [u8]) -> Result<Self, String> {
        if !bytes.starts_with(IDENTIFIER) {
            return Err("it isn't KTX2: it doesn't start with KTX2's identifier".to_owned());
        }
        let Some((header, index)) = bytes.split_first_chunk::<HEADER>() else {
            return Err("it isn't KTX2: it ends within its header".to_owned());
        };
        let words = header[IDENTIFIER.len()..].as_chunks::<4>().0;
        let word = |at: usize| u32::from_le_bytes(words[at]);
        let (format, size, count) = (word(0), [word(2), word(3)], word(7));
        let compressed = (Compressed::ALL.into_iter()).find(|known| known.vulkan() == format);
        if compressed.is_none() && !matches!(format, RGBA8_UNORM | RGBA8_SRGB) {
            return Err(format!(
                "it holds Vulkan's format {format}, not BC7 of sRGB or of values, BC5, BC6H or \
                 RGBA8"
            ));
        }
        // The depth, layers and faces.
        if [word(4), word(5), word(6)] != [0, 0, 1] {
            return Err("it isn't one 2D image".to_owned());
        }
        check_size(size[0], size[1])?;
        let chain = mip_sizes(size[0], size[1]).count() as u32;
        if count != 1 && matches!(compressed, None | Some(Compressed::Bc6h)) {
            let what = if compressed.is_none() {
                "RGBA8"
            } else {
                "BC6H"
            };
            return Err(format!("it has {count} levels of {what}, not 1"));
        }
        if count != 1 && count != chain {
            return Err(format!(
                "it has {count} levels, neither 1 nor the {chain} of its full chain"
            ));
        }
        let zstd = match word(8) {
            0 => false,
            2 => true,
            scheme => return Err(format!("its levels are supercompressed by scheme {scheme}")),
        };
        let index = (index.as_chunks::<LEVEL>().0.get(..count as usize))
            .ok_or("it isn't KTX2: it ends within its levels' index")?;
        let mut levels = Vec::with_capacity(index.len());
        for (i, (level, size)) in index.iter().zip(mip_sizes(size[0], size[1])).enumerate() {
            let numbers = level.as_chunks::<8>().0;
            let [offset, stored, decompressed] =
                [0, 1, 2].map(|at| u64::from_le_bytes(numbers[at]));
            let len = match compressed {
                Some(_) => blocks(size),
                None => texels(size),
            };
            if decompressed != len as u64 || !(zstd || stored == decompressed) {
                return Err(format!(
                    "its level {i} holds {decompressed} bytes in {stored}, not the {len} of its \
                     texels"
                ));
            }
            let data = (usize::try_from(offset)
                .ok()
                .zip(usize::try_from(stored).ok()))
            .and_then(|(offset, stored)| bytes.get(offset..)?.get(..stored))
            .ok_or_else(|| format!("it isn't KTX2: its level {i} runs past its end"))?;
            levels.push((data, len));
        }
        Ok(Self {
            size,
            compressed,
            zstd,
            levels,
        })
    }

    /// The format of an [`Image`] that holds the file for later.
    pub(super) fn format(&self) -> Format {
        let zstd = self.zstd;
        match self.compressed {
            Some(compressed) => Format::Ktx2 {
                compressed,
                mipmapped: self.levels.len() > 1,
                zstd,
            },
            None => Format::Ktx2Rgba8 { zstd },
        }
    }

    /// The levels' texels, the largest level first. The error says what's wrong with a level.
    pub(super) fn decoded(&self) -> Result<Image, String> {
        let mut pixels = super::try_zeros(self.levels.iter().map(|(_, len)| len).sum())?;
        let mut rest = &mut pixels[..];
        for (i, &(data, len)) in self.levels.iter().enumerate() {
            let (level, smaller) = rest.split_at_mut(len);
            rest = smaller;
            if !self.zstd {
                level.copy_from_slice(data);
                continue;
            }
            let written = zstd::bulk::decompress_to_buffer(data, level)
                .map_err(|error| format!("its level {i} doesn't decompress: {error}"))?;
            if written != len {
                return Err(format!(
                    "its level {i} decompresses to {written} bytes, not {len}"
                ));
            }
        }
        let format = match self.compressed {
            Some(compressed) => Format::Bc {
                compressed,
                mipmapped: self.levels.len() > 1,
            },
            None => Format::Rgba8,
        };
        Ok(Image {
            size: self.size,
            pixels,
            format,
        })
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::to_half;
    use gg_renderer::{SkySunData, Texels, find_sky_sun};

    use super::super::tests::{damage, ktx2};
    use super::super::{decode_ktx2, read_ktx2};
    use super::*;
    use super::{sun, with_sun};

    const BC7: u32 = 146;

    /// `file` with `bytes` at `at`.
    fn with(file: &[u8], at: usize, bytes: &[u8]) -> Vec<u8> {
        let mut file = file.to_vec();
        file[at..at + bytes.len()].copy_from_slice(bytes);
        file
    }

    /// A file that isn't as the cooker writes one is refused, saying why.
    #[test]
    fn a_file_that_isnt_the_cookers_is_refused() {
        let blocks = |count: usize| vec![0; count * 16];
        let levels = [blocks(4), blocks(1), blocks(1)];
        let good = ktx2(BC7, [5, 5], &levels, false);
        let packed = ktx2(BC7, [5, 5], &levels, true);
        assert!(decode_ktx2(&good).is_ok() && decode_ktx2(&packed).is_ok());
        let word = |at: usize, value: u32| {
            let at = IDENTIFIER.len() + 4 * at;
            with(&good, at, &value.to_le_bytes())
        };
        // Level 1's offset, its length in the file and its length decompressed.
        let level = |file: &[u8], at: usize, value: u64| {
            with(file, HEADER + LEVEL + 8 * at, &value.to_le_bytes())
        };
        let rgba8 = [vec![0; 16], vec![0; 4]];
        let end = good.len() as u64;
        let cases = [
            (b"\x89PNG\r\n\x1a\n".to_vec(), "identifier"),
            (good[..HEADER - 1].to_vec(), "within its header"),
            (good[..HEADER + 3 * LEVEL - 1].to_vec(), "levels' index"),
            (good[..good.len() - 1].to_vec(), "level 2 runs past"),
            // BC4, and no format, which Basis Universal's files say.
            (ktx2(139, [4, 4], &[blocks(1)], false), "format 139"),
            (word(0, 0), "format 0"),
            (ktx2(BC7, [9000, 1], &[blocks(2250)], true), "9000x1"),
            (word(2, 0), "0x5"),
            (word(3, 0), "5x0"),
            (word(4, 1), "2D"),
            (word(5, 1), "2D"),
            (word(6, 6), "2D"),
            (word(7, 0), "0 levels"),
            (word(7, 2), "2 levels"),
            (word(7, u32::MAX), "4294967295 levels"),
            (ktx2(RGBA8_SRGB, [2, 2], &rgba8, false), "2 levels of RGBA8"),
            (
                ktx2(Compressed::Bc6h.vulkan(), [5, 5], &levels, false),
                "3 levels of BC6H",
            ),
            (word(8, 1), "scheme 1"),
            (word(8, 3), "scheme 3"),
            (ktx2(BC7, [5, 5], &[blocks(3)], false), "not the 64"),
            (level(&good, 0, end - 15), "level 1 runs past"),
            (level(&good, 0, u64::MAX), "level 1 runs past"),
            (level(&good, 1, 15), "in 15"),
            (level(&good, 2, u64::MAX), "not the 16"),
            (level(&packed, 1, u64::MAX), "level 1 runs past"),
            (level(&packed, 1, 5), "level 1 doesn't decompress"),
            (level(&packed, 2, u64::MAX), "not the 16"),
            // Level 1 made level 0, which decompresses to more, and level 0 made level 1.
            (
                with(&packed, HEADER + LEVEL, &packed[HEADER..HEADER + 16]),
                "level 1 doesn't decompress",
            ),
            (
                with(&packed, HEADER, &packed[HEADER + LEVEL..][..16]),
                "level 0 decompresses to 16",
            ),
        ];
        for (file, named) in cases {
            let problem = decode_ktx2(&file).expect_err(named);
            assert!(problem.contains(named), "{named}: {problem}");
        }
    }

    /// A sky's file keeps the sun put in it, or that it has none, and its blocks. A file that
    /// doesn't say, or says what no sky's sun is, gives none to light by.
    #[test]
    fn a_skys_file_keeps_its_sun() {
        let blocks: Vec<u8> = (0..16).collect();
        // One bright texel in a dim sky.
        let size = [64, 32];
        let floats: Vec<u8> = (0..64 * 32)
            .map(|texel| if texel == 660 { 1e4 } else { 0.1 })
            .flat_map(|bright: f32| [bright, 0.9 * bright, 0.7 * bright, 1.0])
            .flat_map(|channel| to_half(channel).to_ne_bytes())
            .collect();
        let found = find_sky_sun(size, &floats, Texels::Hdr).expect("a sun");
        for zstd in [false, true] {
            let bare = ktx2(
                Compressed::Bc6h.vulkan(),
                [4, 4],
                std::slice::from_ref(&blocks),
                zstd,
            );
            assert_eq!(sun(&bare), None);
            for kept in [None, Some(found)] {
                let file = with_sun(&bare, kept);
                assert_eq!(sun(&file), Some(kept));
                assert_eq!(decode_ktx2(&file).expect("a sky").pixels, blocks);
                // As ctt's file has, this one has a key already.
                assert_eq!(sun(&with_sun(&file, None)), Some(None));
                damage(&file, |damaged| {
                    let _ = sun(damaged);
                });
            }
        }
        let mut dark = found.to_bytes();
        dark[28..40].fill(0);
        assert_eq!(SkySunData::from_bytes(&dark), None);
    }

    /// A file cut short is refused. One with a byte changed is refused, or reads to as many bytes
    /// as its size takes, never more than before. Neither panics.
    #[test]
    fn a_damaged_file_is_refused_or_reads_no_more() {
        let levels = [vec![1; 64], vec![2; 16], vec![3; 16]];
        let rgba8 = [(0..24).collect()];
        for zstd in [false, true] {
            for file in [
                ktx2(BC7, [5, 5], &levels, zstd),
                ktx2(RGBA8_SRGB, [3, 2], &rgba8, zstd),
            ] {
                let whole = read_ktx2(file.clone()).expect("whole").decoded_len();
                damage(&file, |damaged| {
                    let Ok(read) = read_ktx2(damaged.to_vec()) else {
                        return;
                    };
                    let len = read.decoded_len();
                    assert!(damaged.len() == file.len() && len <= whole);
                    if let Ok(image) = read.decoded() {
                        assert_eq!(image.pixels.len(), len);
                    }
                });
            }
        }
    }
}
