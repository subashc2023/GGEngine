//! Textures compressed in KTX2, as a game's package holds them.
//!
//! Colors and values go to BC7, and normal maps' X and Y go to BC5. Colors of high dynamic range,
//! such as a sky's, go to BC6H. A texture whose ID file says `exact` goes as RGBA8.
//!
//! A layer's texture and a sky have one level. A model's images have full mip chains, which the
//! engine makes for the cooker as a run makes them. A model's BC7 DDS images keep their blocks and
//! levels.

use ctt::encoders::Encoder;
use ctt::encoders::bc7enc::Bc7encSettings;
use ctt::encoders::ispc::IspcSettings;
use ctt::{
    AlphaMode, ColorSpace, Container, ConvertSettings, Format, FormatDesc, ImageRef,
    PipelineOutput, Quality, SurfaceRef, TargetFormat, TextureKind,
};
use gg_engine::cook::{Compressed, Texels, find_sky_sun, mip_sizes, with_sky_sun};
use gg_engine::{Error, Result};

use crate::codes;

/// The zstd level of each mip level's supercompression.
///
/// It's zstd's highest level short of its ultra levels, which take far more memory. Blocks shrink
/// little at any level, but a higher one reads back no slower.
const ZSTD_LEVEL: i32 = 19;

/// Texture `name`'s `pixels`, compressed into KTX2 as `compressed` says.
///
/// The KTX2 is the form [`decode_ktx2`](gg_engine::cook::decode_ktx2) reads, with each level
/// supercompressed by zstd.
///
/// `pixels` are rows of `size` texels: RGBA8 with alpha not multiplied in, or RGBA of 16-bit floats
/// for BC6H. If `mipmapped`, the rest of their full chain of levels follows, smallest last.
///
/// - sRGB colors go to BC7 by bc7enc_rdo's perceptual encoder. Values, as stored, go to BC7 by the
///   same encoder weighing each channel alike.
/// - A normal map's X and Y, in red and green, go to BC5 by Intel's ISPC Texture Compressor, which
///   drops blue and alpha. Colors of high dynamic range go to BC6H by the same, which drops alpha.
///
/// The same pixels compress to the same bytes every time on one machine.
///
/// Fails with `cook.uncompressed` if ctt can't compress them.
///
/// # Panics
///
/// - `pixels` don't fill the levels exactly.
pub(crate) fn compress(
    name: &str,
    size: [u32; 2],
    pixels: &[u8],
    mipmapped: bool,
    compressed: Compressed,
) -> Result<Vec<u8>> {
    let levels = mip_sizes(size[0], size[1]).take(if mipmapped { usize::MAX } else { 1 });
    let texel = if compressed == Compressed::Bc6h { 8 } else { 4 };
    let mut surfaces = Vec::new();
    let mut at = 0;
    for [width, height] in levels {
        let len = width as usize * height as usize * texel as usize;
        surfaces.push(SurfaceRef {
            data: &pixels[at..at + len],
            width,
            height,
            depth: 1,
            stride: width * texel,
            slice_stride: 0,
        });
        at += len;
    }
    assert_eq!(
        at,
        pixels.len(),
        "the pixels fill texture {name:?}'s levels"
    );
    // bc7enc_rdo weighs colors' channels by how much each shows, which a map's values aren't.
    let bc7 = |perceptual| {
        Encoder::Bc7enc(Bc7encSettings {
            perceptual,
            ..Bc7encSettings::default()
        })
    };
    let (input, color_space, output, encoder) = match compressed {
        Compressed::Bc7Srgb => (
            Format::R8G8B8A8_SRGB,
            ColorSpace::Srgb,
            Format::BC7_SRGB_BLOCK,
            bc7(true),
        ),
        Compressed::Bc7Unorm => (
            Format::R8G8B8A8_UNORM,
            ColorSpace::Linear,
            Format::BC7_UNORM_BLOCK,
            bc7(false),
        ),
        Compressed::Bc5 => (
            Format::R8G8B8A8_UNORM,
            ColorSpace::Linear,
            Format::BC5_UNORM_BLOCK,
            Encoder::Intel(IspcSettings::default()),
        ),
        Compressed::Bc6h => (
            Format::R16G16B16A16_SFLOAT,
            ColorSpace::Linear,
            Format::BC6H_UFLOAT_BLOCK,
            Encoder::Intel(IspcSettings::default()),
        ),
    };
    let image = ImageRef {
        surfaces: vec![surfaces],
        kind: TextureKind::Texture2D,
        desc: FormatDesc {
            format: input,
            color_space,
            // Opaque, though alpha isn't multiplied in. ctt multiplies alpha in as it reads and
            // divides it out for the encoder, which blackens a transparent texel's color. A run's
            // filtering mixes that black into its neighbors, where a development run's texture
            // keeps the color. Taken as opaque, texels reach the encoder as they are, and alpha is
            // compressed like the colors.
            alpha: AlphaMode::Opaque,
        },
    };
    let settings = ConvertSettings {
        format: Some(TargetFormat::Compressed {
            format: output,
            encoder,
        }),
        container: Container::ktx2_zstd(ZSTD_LEVEL),
        quality: Quality::Basic,
        // Its levels are the engine's, as given.
        mipmap: false,
        ..ConvertSettings::default()
    };
    let uncompressed = |problem: String| {
        let message = format!("texture {name:?} doesn't compress to {compressed:?}: {problem}");
        Error::new(codes::COOK_UNCOMPRESSED, message)
    };
    match ctt::convert(image, settings) {
        Ok(PipelineOutput::Encoded(bytes)) => Ok(bytes),
        Ok(PipelineOutput::Raw(_)) => Err(uncompressed("ctt gave no KTX2".to_owned())),
        Err(error) => Err(uncompressed(error.to_string())),
    }
}

/// Sky `name`'s `pixels`, rows of `size` texels of RGBA in 16-bit floats, compressed as BC6H, with
/// its sun as they hold it, for a run to light by as development's do.
///
/// Fails as [`compress`] does.
pub(crate) fn sky(name: &str, size: [u32; 2], pixels: &[u8]) -> Result<Vec<u8>> {
    let sun = find_sky_sun(size, pixels, Texels::Hdr);
    let compressed = compress(name, size, pixels, false, Compressed::Bc6h)?;
    Ok(with_sky_sun(&compressed, sun))
}

/// Texture `name`'s `pixels`, rows of `size` RGBA8 texels, kept exact in KTX2: one level of
/// RGBA8 (UNORM when `unorm`, else sRGB), supercompressed by zstd.
///
/// Fails with `cook.uncompressed` if ctt can't write them.
pub(crate) fn exact(name: &str, size: [u32; 2], pixels: &[u8], unorm: bool) -> Result<Vec<u8>> {
    let [width, height] = size;
    assert_eq!(
        pixels.len(),
        width as usize * height as usize * 4,
        "the pixels fill texture {name:?}"
    );
    let (format, color_space) = if unorm {
        (Format::R8G8B8A8_UNORM, ColorSpace::Linear)
    } else {
        (Format::R8G8B8A8_SRGB, ColorSpace::Srgb)
    };
    let image = ImageRef {
        surfaces: vec![vec![SurfaceRef {
            data: pixels,
            width,
            height,
            depth: 1,
            stride: width * 4,
            slice_stride: 0,
        }]],
        kind: TextureKind::Texture2D,
        desc: FormatDesc {
            format,
            color_space,
            // As in `compress`: texels reach the container as they are.
            alpha: AlphaMode::Opaque,
        },
    };
    let settings = ConvertSettings {
        format: Some(TargetFormat::Uncompressed(format)),
        container: Container::ktx2_zstd(ZSTD_LEVEL),
        mipmap: false,
        ..ConvertSettings::default()
    };
    let unwritten = |problem: String| {
        let message = format!("texture {name:?} doesn't go into KTX2 as RGBA8: {problem}");
        Error::new(codes::COOK_UNCOMPRESSED, message)
    };
    match ctt::convert(image, settings) {
        Ok(PipelineOutput::Encoded(bytes)) => Ok(bytes),
        Ok(PipelineOutput::Raw(_)) => Err(unwritten("ctt gave no KTX2".to_owned())),
        Err(error) => Err(unwritten(error.to_string())),
    }
}

/// Texture `name`'s BC7 `blocks`, as a model's DDS image holds them, kept as they are.
///
/// They go into KTX2 as [`compress`] writes it. They're `size` texels' first level, or if
/// `mipmapped` its full chain, of sRGB or values as `compressed` says.
///
/// Fails with `cook.uncompressed` if ctt can't write them.
///
/// # Panics
///
/// - `compressed` isn't BC7.
/// - `blocks` don't fill the levels exactly.
pub(crate) fn keep(
    name: &str,
    size: [u32; 2],
    blocks: &[u8],
    mipmapped: bool,
    compressed: Compressed,
) -> Result<Vec<u8>> {
    let (format, color_space) = match compressed {
        Compressed::Bc7Srgb => (Format::BC7_SRGB_BLOCK, ColorSpace::Srgb),
        Compressed::Bc7Unorm => (Format::BC7_UNORM_BLOCK, ColorSpace::Linear),
        other => panic!("texture {name:?}'s blocks are kept as BC7, not as {other:?}"),
    };
    let levels = mip_sizes(size[0], size[1]).take(if mipmapped { usize::MAX } else { 1 });
    let mut surfaces = Vec::new();
    let mut at = 0;
    for [width, height] in levels {
        // A row of blocks of 4 by 4 texels, 16 bytes each, which cover the level's edges.
        let stride = width.div_ceil(4) * 16;
        let len = (stride * height.div_ceil(4)) as usize;
        surfaces.push(SurfaceRef {
            data: &blocks[at..at + len],
            width,
            height,
            depth: 1,
            stride,
            slice_stride: 0,
        });
        at += len;
    }
    assert_eq!(
        at,
        blocks.len(),
        "the blocks fill texture {name:?}'s levels"
    );
    let image = ImageRef {
        surfaces: vec![surfaces],
        kind: TextureKind::Texture2D,
        desc: FormatDesc {
            format,
            color_space,
            alpha: AlphaMode::Opaque,
        },
    };
    // No format to convert to: ctt passes the blocks through as they are.
    let settings = ConvertSettings {
        container: Container::ktx2_zstd(ZSTD_LEVEL),
        mipmap: false,
        ..ConvertSettings::default()
    };
    let unwritten = |problem: String| {
        let message = format!("texture {name:?}'s blocks don't go into KTX2: {problem}");
        Error::new(codes::COOK_UNCOMPRESSED, message)
    };
    match ctt::convert(image, settings) {
        Ok(PipelineOutput::Encoded(bytes)) => Ok(bytes),
        Ok(PipelineOutput::Raw(_)) => Err(unwritten("ctt gave no KTX2".to_owned())),
        Err(error) => Err(unwritten(error.to_string())),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use gg_engine::cook::{Format as ImageFormat, Image, decode_ktx2, read_image, sky_sun};
    use gg_engine::math::{Vec3, from_half, libm, to_degrees, to_half};

    use super::*;

    /// A level's `blocks`, BC7 or BC5 as `compressed` says, decoded as a GPU does.
    /// The result is rows of `size` RGBA8 texels, top first. BC5's texels have blue 0 and alpha
    /// 255.
    pub(crate) fn decoded(
        blocks: &[u8],
        [width, height]: [u32; 2],
        compressed: Compressed,
    ) -> Vec<[u8; 4]> {
        let (width, height) = (width as usize, height as usize);
        let across = width.div_ceil(4);
        let mut texels = vec![[0; 4]; width * height];
        for (i, block) in blocks.as_chunks::<16>().0.iter().enumerate() {
            let mut decoded = [[0; 4]; 16];
            if compressed == Compressed::Bc5 {
                let mut rg = [0; 32];
                bcdec_rs::bc5(block, &mut rg, 8, false);
                for (texel, &[r, g]) in decoded.iter_mut().zip(rg.as_chunks::<2>().0) {
                    *texel = [r, g, 0, 255];
                }
            } else {
                bcdec_rs::bc7(block, decoded.as_flattened_mut(), 16);
            }
            let (left, top) = (i % across * 4, i / across * 4);
            for (j, texel) in decoded.iter().enumerate() {
                let (x, y) = (left + j % 4, top + j / 4);
                // A block that covers the level's edge holds texels past it.
                if x < width && y < height {
                    texels[y * width + x] = *texel;
                }
            }
        }
        texels
    }

    /// Whether each channel of `texel` is within compression's loss of `expected`'s.
    fn close(texel: [u8; 4], expected: [u8; 4]) -> bool {
        (texel.iter().zip(expected)).all(|(&got, want)| got.abs_diff(want) <= 3)
    }

    /// A texture compresses to KTX2 a run reads back.
    /// BC7 decodes to its colors, a transparent texel's too, or to its values. BC5 decodes to a
    /// normal map's X and Y.
    #[test]
    fn a_texture_compresses_to_what_it_holds() {
        // 8x4 texels: opaque on the left, transparent but colored on the right.
        let (opaque, clear) = ([201, 41, 91, 255], [31, 201, 61, 0]);
        let texel = |i: usize| if i % 8 < 4 { opaque } else { clear };
        let pixels: Vec<u8> = (0..32).flat_map(texel).collect();
        for compressed in [Compressed::Bc7Srgb, Compressed::Bc7Unorm, Compressed::Bc5] {
            let ktx2 = compress("halves", [8, 4], &pixels, false, compressed).expect("compressed");
            let image = decode_ktx2(&ktx2).expect("KTX2 a run reads");
            assert_eq!(image.size, [8, 4]);
            let format = ImageFormat::Bc {
                compressed,
                mipmapped: false,
            };
            assert_eq!(image.format, format);
            for (i, got) in decoded(&image.pixels, [8, 4], compressed)
                .into_iter()
                .enumerate()
            {
                let [r, g, b, a] = texel(i);
                let expected = match compressed {
                    Compressed::Bc5 => [r, g, 0, 255],
                    Compressed::Bc7Srgb | Compressed::Bc7Unorm => [r, g, b, a],
                    Compressed::Bc6h => unreachable!("RGBA8 isn't compressed as BC6H"),
                };
                assert!(
                    close(got, expected),
                    "{compressed:?}'s texel {i}: {got:?}, not {expected:?}"
                );
            }
        }
    }

    /// Four colors in the same block come back byte for byte.
    #[test]
    fn a_texture_kept_exact_reads_back_as_it_was() {
        let colors = [
            [12, 200, 90, 255],
            [250, 10, 30, 255],
            [0, 0, 0, 0],
            [99, 98, 97, 128],
        ];
        let pixels: Vec<u8> = (0..6 * 5).flat_map(|at| colors[at * 7 % 4]).collect();
        let ktx2 = exact("t.png", [6, 5], &pixels, false).expect("written");
        let image = decode_ktx2(&ktx2).expect("reads");
        assert_eq!(image.size, [6, 5]);
        assert_eq!(image.format, ImageFormat::Rgba8);
        assert_eq!(image.pixels, pixels);
    }

    /// A texture cut short, as a damaged download's may be, is refused. One with a byte changed is
    /// refused, or reads to no more than before. Neither panics.
    #[test]
    fn a_damaged_texture_is_refused_or_reads_no_more() {
        let pixels: Vec<u8> = (0..6 * 5 * 4).map(|at| at as u8).collect();
        let (size, bc7) = ([6, 5], Compressed::Bc7Srgb);
        let compressed = compress("t.png", size, &pixels, false, bc7).expect("compressed");
        for ktx2 in [
            compressed,
            exact("t.png", size, &pixels, false).expect("written"),
        ] {
            let whole = decode_ktx2(&ktx2).expect("reads");
            for len in 0..ktx2.len() {
                assert!(
                    decode_ktx2(&ktx2[..len]).is_err(),
                    "{len} of {} bytes",
                    ktx2.len()
                );
            }
            for (at, flipped) in (0..ktx2.len()).flat_map(|at| [1, 2, 64, 255].map(|by| (at, by))) {
                let mut damaged = ktx2.clone();
                damaged[at] ^= flipped;
                if let Ok(image) = decode_ktx2(&damaged) {
                    assert!(image.pixels.len() <= whole.pixels.len(), "byte {at}");
                }
            }
        }
    }

    /// Colors of high dynamic range compress to BC6H a run reads back.
    /// Each block decodes to its color within compression's loss, far past 1 and below it.
    #[test]
    fn colors_of_high_dynamic_range_compress_to_bc6h() {
        // 8x4 texels, a block of each color.
        let (bright, dim) = ([40.0, 2.0, 0.5], [0.25, 0.75, 0.0]);
        let texel = |i: usize| if i % 8 < 4 { bright } else { dim };
        let pixels: Vec<u8> = (0..32)
            .flat_map(|i| {
                let [r, g, b] = texel(i);
                [r, g, b, 1.0].map(|value: f32| to_half(value).to_ne_bytes())
            })
            .flatten()
            .collect();
        let bc6h = Compressed::Bc6h;
        let ktx2 = compress("sky", [8, 4], &pixels, false, bc6h).expect("compressed");
        let image = decode_ktx2(&ktx2).expect("KTX2 a run reads");
        let format = ImageFormat::Bc {
            compressed: bc6h,
            mipmapped: false,
        };
        assert_eq!((image.size, image.format), ([8, 4], format));
        let blocks = image.pixels.as_chunks::<16>().0;
        assert_eq!(blocks.len(), 2);
        for (block, expected) in blocks.iter().zip([bright, dim]) {
            let mut decoded = [0.0; 48];
            bcdec_rs::bc6h_float(block, &mut decoded, 12, false);
            for got in decoded.as_chunks::<3>().0 {
                let near = (got.iter().zip(expected))
                    .all(|(&got, want)| (got - want).abs() <= 0.02 * want + 0.005);
                assert!(near, "{got:?}, not {expected:?}");
            }
        }
    }

    /// Real textures lose little to their blocks, so a package shows what a development run does: a
    /// paving's colors, surface and normals, and a cloudy sky.
    ///
    /// Each bound is about a quarter over what the encoders lose. BC7's fastest settings go past the
    /// colors', and a map weighed as colors past the surface's.
    #[test]
    fn real_textures_lose_little_to_compression() {
        let textures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/textures");
        let read = |file: &str| read_image(file, &textures.join(file)).expect("an image");
        let blocks = |image: &Image, compressed| {
            let ktx2 = compress("t", image.size, &image.pixels, false, compressed);
            decode_ktx2(&ktx2.expect("compressed"))
                .expect("reads")
                .pixels
        };
        // The root of the mean square of `errors`.
        let rms = |errors: &mut dyn Iterator<Item = f32>| {
            let (sum, count) = errors.fold((0.0, 0), |(sum, count), error| {
                (sum + error * error, count + 1)
            });
            (sum / count as f32).sqrt()
        };
        // Of 255, by channel, over `file`'s texels.
        let lost = |file: &str, compressed| {
            let image = read(file);
            let got = decoded(&blocks(&image, compressed), image.size, compressed);
            let texels = image.pixels.as_chunks::<4>().0;
            [0, 1, 2].map(|channel| {
                let pairs = got.iter().zip(texels);
                rms(&mut pairs.map(|(a, b)| f32::from(a[channel].abs_diff(b[channel]))))
            })
        };
        let colors = lost("paving.png", Compressed::Bc7Srgb);
        let surface = lost("paving.surface.png", Compressed::Bc7Unorm);

        let map = read("paving.normal.png");
        let bc5 = Compressed::Bc5;
        let got = decoded(&blocks(&map, bc5), map.size, bc5);
        // The normal a surface shades by, of the X and Y a map holds.
        let normal = |texel: &[u8; 4]| {
            let [x, y] = [texel[0], texel[1]].map(|of| f32::from(of) / 127.5 - 1.0);
            Vec3::new(x, y, (1.0 - x * x - y * y).max(0.0).sqrt()).normalize()
        };
        let turned = got.iter().zip(map.pixels.as_chunks::<4>().0);
        let turned = turned.map(|(a, b)| to_degrees(normal(a).angle_between(normal(b))));
        let normals = rms(&mut { turned });

        let sky = read("sky.hdr");
        let [width, height] = sky.size.map(|side| side as usize);
        let compressed = blocks(&sky, Compressed::Bc6h);
        let mut errors = Vec::new();
        for (at, block) in compressed.as_chunks::<16>().0.iter().enumerate() {
            let mut texels = [0.0; 48];
            bcdec_rs::bc6h_float(block, &mut texels, 12, false);
            let (left, top) = (at % (width / 4) * 4, at / (width / 4) * 4);
            for (i, got) in texels.as_chunks::<3>().0.iter().enumerate() {
                let texel = (top + i / 4) * width + left + i % 4;
                let halves = sky.pixels[texel * 8..].as_chunks::<2>().0;
                for (got, half) in got.iter().zip(halves) {
                    let want = from_half(u16::from_ne_bytes(*half));
                    errors.push(libm::logf(got.max(1e-3) / want.max(1e-3)));
                }
            }
        }
        assert_eq!(errors.len(), width * height * 3);
        let sky = rms(&mut errors.into_iter());
        let within =
            |lost: [f32; 3], most: [f32; 3]| lost.iter().zip(most).all(|(of, most)| *of < most);
        assert!(within(colors, [2.6, 2.2, 7.8]), "colors: {colors:?} of 255");
        assert!(within(surface, [0.45; 3]), "surface: {surface:?} of 255");
        assert!(normals < 3.0, "normals: {normals} degrees");
        assert!(sky < 0.01, "the sky: {sky} of its light");
    }

    /// A sky's file keeps the sun of its floats, whose color its blocks lose.
    #[test]
    fn a_skys_sun_keeps_its_color() {
        let size = [64, 32];
        // A sun of a few texels in a blue sky, whitest at its middle and redder round it.
        let texel = |i: usize| {
            let (x, y) = ((i % 64) as f32 - 21.3, (i / 64) as f32 - 9.6);
            let near = 1.0 / (1.0 + x * x + y * y);
            let near = near * near * near * near * near * near;
            [
                0.2 + 3e4 * near,
                0.4 + 2.9e4 * near,
                1.0 + 2.6e4 * near * near,
                1.0,
            ]
        };
        let pixels: Vec<u8> = (0..64 * 32)
            .flat_map(texel)
            .flat_map(|value| to_half(value).to_ne_bytes())
            .collect();
        let found = find_sky_sun(size, &pixels, Texels::Hdr);
        assert!(found.is_some());
        let file = sky("sky", size, &pixels).expect("compressed");
        assert_eq!(sky_sun(&file), Some(found));
        let blocks = decode_ktx2(&file).expect("KTX2 a run reads").pixels;
        assert_ne!(find_sky_sun(size, &blocks, Texels::Bc6h), found);
    }

    /// A full chain compresses to KTX2 a run reads back, and to the same bytes every time.
    /// Each level's blocks are where a run looks, largest first.
    #[test]
    fn a_textures_levels_compress_in_their_order() {
        let sizes: [[u32; 2]; 4] = [[13, 5], [6, 2], [3, 1], [1, 1]];
        let colors = [
            [201, 41, 91, 255],
            [31, 201, 61, 255],
            [41, 91, 221, 128],
            [233, 211, 33, 7],
        ];
        let pixels: Vec<u8> = (sizes.iter().zip(colors))
            .flat_map(|(&[width, height], color)| color.repeat((width * height) as usize))
            .collect();
        let colored = Compressed::Bc7Srgb;
        let chain = compress("levels", [13, 5], &pixels, true, colored).expect("compressed");
        let image = decode_ktx2(&chain).expect("KTX2 a run reads");
        let format = ImageFormat::Bc {
            compressed: colored,
            mipmapped: true,
        };
        assert_eq!(image.size, sizes[0]);
        assert_eq!(image.format, format);
        let mut at = 0;
        for (level, (&size, color)) in sizes.iter().zip(colors).enumerate() {
            let len = (size[0].div_ceil(4) * size[1].div_ceil(4) * 16) as usize;
            let texels = decoded(&image.pixels[at..at + len], size, colored);
            assert!(
                texels.iter().all(|&got| close(got, color)),
                "level {level}: {texels:?}"
            );
            at += len;
        }
        assert_eq!(at, image.pixels.len(), "every level's blocks, and no more");
        let again = compress("levels", [13, 5], &pixels, true, colored).expect("compressed");
        assert_eq!(again, chain, "the same bytes");
    }
}
