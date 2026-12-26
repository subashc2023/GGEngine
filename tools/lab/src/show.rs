//! Light as a person sees it: tonemapped as the engine shows it, or as a map of where realtime is
//! too bright and too dark, and both as PNGs.

use gg_core::math::{Mat3, Vec3, libm, linear_to_srgb, srgb_to_linear};

use crate::Image;
use crate::each_row;
use crate::score::{LUMA, finite};

/// How light past what a display gives shows, as the engine's `Tonemapper` names them.
///
/// The formulas are `shaders/tonemap.slang`'s for an SDR display, before its dither.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tonemapper {
    PbrNeutral,
    Aces,
    Agx,
    Photographic,
    #[default]
    None,
}

impl Tonemapper {
    /// By its name in a scene file.
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "PbrNeutral" => Self::PbrNeutral,
            "Aces" => Self::Aces,
            "Agx" => Self::Agx,
            "Photographic" => Self::Photographic,
            "None" => Self::None,
            _ => return None,
        })
    }

    /// Exposed light as a display's, from 0 to 1.
    pub fn shown(self, light: [f32; 3]) -> Vec3 {
        let light = finite(light);
        let shown = match self {
            Self::PbrNeutral => pbr_neutral(light),
            Self::Aces => aces(light),
            Self::Agx => agx(light),
            Self::Photographic => photographic(light),
            Self::None => light,
        };
        shown.clamp(Vec3::ZERO, Vec3::ONE)
    }
}

fn pbr_neutral(mut color: Vec3) -> Vec3 {
    const START: f32 = 0.8 - 0.04;
    let least = color.min_element();
    let offset = if least < 0.08 {
        least - 6.25 * least * least
    } else {
        0.04
    };
    color -= offset;
    let peak = color.max_element();
    if peak < START {
        return color;
    }
    let room = 1.0 - START;
    let rolled = 1.0 - room * room / (peak + room - START);
    color *= rolled / peak;
    let white = 1.0 - 1.0 / (0.15 * (peak - rolled) + 1.0);
    color.lerp(Vec3::splat(rolled), white)
}

/// What light that shows `traced` is multiplied by for the engine's `AutoExposure` to have settled on
/// it, `compensation` stops brighter than it meters, or 1 for a black picture.
///
/// It meters as `shaders/exposure.slang` does: the mean of the pixels' log2 luminance between two
/// `percentiles`, as shares of the pixels that aren't black, shown as a reflected-light meter calls
/// for (`light_scale` in `exposure.rs`). Its least and most exposure aren't known here.
pub fn adapted(traced: &Image, percentiles: [f32; 2], compensation: f32) -> f32 {
    /// The stops from the light metered to the exposure value it calls for.
    const METER: f32 = 3.0;
    let lit = traced.pixels.iter().map(|&light| finite(light).dot(LUMA));
    let mut stops: Vec<f32> = lit.filter(|&lit| lit > 0.0).map(libm::log2f).collect();
    if stops.is_empty() {
        return 1.0;
    }
    stops.sort_by(f32::total_cmp);
    let [low, high] = percentiles.map(|share| (share * stops.len() as f32) as usize);
    let low = low.min(stops.len() - 1);
    let metered = &stops[low..high.clamp(low + 1, stops.len())];
    let mean = metered.iter().sum::<f32>() / metered.len() as f32;
    libm::exp2f(compensation - METER - mean) / 1.2
}

/// A matrix by its rows, as the shader writes it.
const fn rows([a, b, c]: [[f32; 3]; 3]) -> Mat3 {
    Mat3::from_cols_array_2d(&[[a[0], b[0], c[0]], [a[1], b[1], c[1]], [a[2], b[2], c[2]]])
}

fn aces(color: Vec3) -> Vec3 {
    const INPUT: Mat3 = rows([
        [0.59719, 0.35458, 0.04823],
        [0.07600, 0.90834, 0.01566],
        [0.02840, 0.13383, 0.83777],
    ]);
    const OUTPUT: Mat3 = rows([
        [1.60475, -0.53108, -0.07367],
        [-0.10208, 1.10813, -0.00605],
        [-0.00327, -0.07276, 1.07602],
    ]);
    let color = INPUT * (color / 0.6);
    let over = color * (color + 0.024_578_6) - 0.000_090_537;
    let under = color * (0.983_729 * color + 0.432_951) + 0.238_081;
    OUTPUT * (over / under)
}

// The shader multiplies rows by these, so its rows are the columns here.
const TO_REC2020: Mat3 = Mat3::from_cols_array_2d(&[
    [0.6274, 0.0691, 0.0164],
    [0.3293, 0.9195, 0.0880],
    [0.0433, 0.0113, 0.8956],
]);
const FROM_REC2020: Mat3 = Mat3::from_cols_array_2d(&[
    [1.6605, -0.1246, -0.0182],
    [-0.5876, 1.1329, -0.1006],
    [-0.0728, -0.0083, 1.1187],
]);

fn agx(color: Vec3) -> Vec3 {
    const INSET: Mat3 = Mat3::from_cols_array_2d(&[
        [0.856_627_15, 0.137_318_97, 0.111_898_21],
        [0.095_121_24, 0.761_242, 0.076_799_42],
        [0.048_251_606, 0.101_439_04, 0.811_302_37],
    ]);
    const OUTSET: Mat3 = Mat3::from_cols_array_2d(&[
        [1.127_100_6, -0.141_329_76, -0.141_329_76],
        [-0.110_606_64, 1.157_823_7, -0.110_606_64],
        [-0.016_493_939, -0.016_493_939, 1.251_936_4],
    ]);
    const DARKEST: f32 = -12.47393;
    const BRIGHTEST: f32 = 4.026069;
    let color = INSET * (TO_REC2020 * color);
    let x = color.to_array().map(|of| {
        let stops = libm::log2f(of.max(1e-10));
        ((stops - DARKEST) / (BRIGHTEST - DARKEST)).clamp(0.0, 1.0)
    });
    let x = Vec3::from_array(x);
    let x2 = x * x;
    let x4 = x2 * x2;
    let color =
        15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x
            - 0.00232;
    let color = (OUTSET * color).to_array();
    let color = color.map(|of| libm::powf(of.max(0.0), 2.2));
    FROM_REC2020 * Vec3::from_array(color)
}

fn photographic(color: Vec3) -> Vec3 {
    const TOE: f32 = 0.2152;
    const KNEE: f32 = 0.444;
    const WHITE: f32 = 0.025;
    const TO_LMS: Mat3 = rows([
        [0.412_109_38, 0.523_925_8, 0.063_964_844],
        [0.166_748_05, 0.720_459, 0.112_792_97],
        [0.024_169_922, 0.075_439_45, 0.900_390_6],
    ]);
    const TO_ICTCP: Mat3 = rows([
        [0.5, 0.5, 0.0],
        [1.613_769_5, -3.323_486_3, 1.709_716_8],
        [4.378_174, -4.245_605_5, -0.132_568_36],
    ]);
    // PQ's constants.
    const M1: f32 = 0.159_301_76;
    const M2: f32 = 78.84375;
    const C1: f32 = 0.835_937_5;
    const C2: f32 = 18.851_563;
    const C3: f32 = 18.6875;
    let each = |of: Vec3, curve: &dyn Fn(f32) -> f32| Vec3::from_array(of.to_array().map(curve));
    let eased = |of: f32, from: f32, to: f32| {
        let t = ((of - from) / (to - from)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let pq = |of: f32| {
        let p = libm::powf(of * WHITE, M1);
        libm::powf((C1 + C2 * p) / (1.0 + C3 * p), M2)
    };
    let ictcp = |of: Vec3| TO_ICTCP * each(TO_LMS * of, &pq);
    let color = TO_REC2020 * color;
    let curved = each(color, &|of| {
        if of > KNEE {
            let past = of - KNEE;
            return KNEE + past / (1.0 + past / (1.0 - KNEE));
        }
        let toe = TOE * libm::powf(of / TOE, 1.28);
        toe + (of - toe) * eased(of, 0.0, TOE)
    });
    let seen = ictcp(color);
    let chroma = 1.0 - eased(seen.x / pq(1.0), 0.98, 1.16);
    let encoded = Vec3::new(ictcp(curved).x, seen.y * chroma, seen.z * chroma);
    let lms = each(TO_ICTCP.inverse() * encoded, &|of| {
        let p = libm::powf(of.max(0.0), 1.0 / M2);
        libm::powf((p - C1).max(0.0) / (C2 - C3 * p), 1.0 / M1) / WHITE
    });
    FROM_REC2020 * curved.lerp(TO_LMS.inverse() * lms, 0.6)
}

/// `light` as `tonemapper` shows it: a display's light, from 0 to 1.
pub fn shown(light: &Image, tonemapper: Tonemapper) -> Image {
    painted(light, |at| tonemapper.shown(light.pixels[at]).to_array())
}

/// The most the [`map`] tells apart: realtime this many times the traced light, or its inverse, in
/// powers of 2.
pub const STOPS: f32 = 2.0;

/// Where `realtime` is too bright, in red, and too dark, in blue, against `traced`: the brighter,
/// the farther off, by the log of their ratio, up to [`STOPS`]. Black where they agree.
///
/// Each has 1% of the picture's mean traced light added, its sky's too, where
/// [`score`](crate::score()) takes the surfaces' mean.
/// The images are of one size.
pub fn map(realtime: &Image, traced: &Image) -> Image {
    let luma = |light: [f32; 3]| finite(light).dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let sum: f64 = (traced.pixels.iter()).map(|&of| f64::from(luma(of))).sum();
    let floor = (sum / traced.pixels.len().max(1) as f64) as f32 * 0.01;
    let floor = floor.max(f32::MIN_POSITIVE);
    painted(realtime, |at| {
        let ratio = (luma(realtime.pixels[at]) + floor) / (luma(traced.pixels[at]) + floor);
        map_color(libm::log2f(ratio)).to_array()
    })
}

/// What the [`map`] shows for realtime `stops` powers of 2 brighter than the traced light, as a
/// display's light.
pub fn map_color(stops: f32) -> Vec3 {
    let off = (stops / STOPS).clamp(-1.0, 1.0);
    let (color, off) = if off >= 0.0 {
        (Vec3::new(1.0, 0.12, 0.05), off)
    } else {
        (Vec3::new(0.05, 0.25, 1.0), -off)
    };
    // The square is about a display's own curve, so equal steps in stops look equal.
    color * off * off
}

/// An image of `like`'s size whose pixel at each place `paint` gives.
fn painted(like: &Image, paint: impl Fn(usize) -> [f32; 3] + Sync) -> Image {
    let width = like.size[0] as usize;
    let mut pixels = vec![[0.0; 3]; like.pixels.len()];
    each_row(&mut pixels, width, |y, row| {
        for (x, pixel) in row.iter_mut().enumerate() {
            *pixel = paint(y * width + x);
        }
    });
    Image {
        size: like.size,
        pixels,
    }
}

/// `shown`, a display's light from 0 to 1, as an 8-bit sRGB PNG file.
pub fn png(shown: &Image) -> Result<Vec<u8>, String> {
    let bytes: Vec<u8> = (shown.pixels.as_flattened().iter())
        .map(|&of| byte(of))
        .collect();
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, shown.size[0], shown.size[1]);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let encoded = encoder.write_header().and_then(|mut writer| {
        writer.write_image_data(&bytes)?;
        writer.finish()
    });
    encoded.map_err(|error| error.to_string())?;
    Ok(file)
}

/// The display's light, from 0 to 1, that an 8-bit PNG file of RGB or RGBA shows, or why it doesn't
/// read.
pub fn read_png(file: &[u8]) -> Result<Image, String> {
    let read = || {
        let mut reader = png::Decoder::new(std::io::Cursor::new(file)).read_info()?;
        let mut bytes = vec![0; reader.output_buffer_size().unwrap_or_default()];
        let info = reader.next_frame(&mut bytes)?;
        bytes.truncate(info.buffer_size());
        Ok::<_, png::DecodingError>((info, bytes))
    };
    let (info, bytes) = read().map_err(|error| error.to_string())?;
    let channels = match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgb, png::BitDepth::Eight) => 3,
        (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
        (color, depth) => return Err(format!("it holds {color:?} in {depth:?} bits")),
    };
    let light: [f32; 256] = std::array::from_fn(|byte| srgb_to_linear(byte as f32 / 255.0));
    let pixels = bytes.chunks_exact(channels);
    Ok(Image {
        size: [info.width, info.height],
        pixels: pixels
            .map(|pixel| [0, 1, 2].map(|at| light[usize::from(pixel[at])]))
            .collect(),
    })
}

/// A display's `light` as its sRGB byte.
fn byte(light: f32) -> u8 {
    (linear_to_srgb(light.clamp(0.0, 1.0)) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Vec3, b: Vec3) {
        assert!(a.distance(b) < 2e-3, "{a} isn't {b}");
    }

    /// Gray light of any exposure adapts to an eighth of what saturates, over 1.2 for the headroom,
    /// and twice as bright a stop up. What's past the percentiles and black pixels don't count.
    #[test]
    fn a_picture_adapts_as_the_engine_meters() {
        let of = |pixels: &[f32], compensation| {
            let traced = Image {
                size: [pixels.len() as u32, 1],
                pixels: pixels.iter().map(|&of| [of; 3]).collect(),
            };
            adapted(&traced, [0.1, 0.9], compensation)
        };
        let near = |a: f32, b: f32| assert!((a / b - 1.0).abs() < 1e-4, "{a} isn't {b}");
        for light in [0.01, 1.0, 300.0] {
            near(of(&[light], 0.0) * light, 1.0 / 9.6);
            near(of(&[light], 1.0) * light, 2.0 / 9.6);
        }
        let mut mixed = [1.0; 12];
        (mixed[0], mixed[1], mixed[2], mixed[11]) = (0.0, 0.0, 1e-6, 1e6);
        mixed[7] = 4.0;
        mixed[8] = 0.25;
        near(of(&mixed, 0.0), 1.0 / 9.6);
        near(of(&[0.0; 4], 0.0), 1.0);
    }

    /// Each tonemapper at places its curve is known: PBR Neutral keeps colors below its knee less
    /// 0.04, ACES maps 0.6 to 0.6191 before its output's matrix, which keeps gray, AgX maps 1 to
    /// 0.59, and the photographic curve keeps middle gray and a color's hue.
    #[test]
    fn tonemappers_show_what_the_engine_does() {
        let gray = |tonemapper: Tonemapper, of: f32| tonemapper.shown([of; 3]);
        near(gray(Tonemapper::PbrNeutral, 0.5), Vec3::splat(0.46));
        near(gray(Tonemapper::PbrNeutral, 0.0), Vec3::ZERO);
        near(
            Tonemapper::PbrNeutral.shown([0.5, 0.2, 0.0]),
            Vec3::new(0.5, 0.2, 0.0),
        );
        near(gray(Tonemapper::Aces, 0.6), Vec3::splat(0.6191));
        near(gray(Tonemapper::Agx, 1.0), Vec3::splat(0.590));
        near(gray(Tonemapper::Photographic, 0.18), Vec3::splat(0.18));
        near(gray(Tonemapper::Photographic, 1.0), Vec3::splat(0.722));
        near(
            Tonemapper::Photographic.shown([0.5, 0.2, 0.05]),
            Vec3::new(0.499, 0.199, 0.044),
        );
        near(gray(Tonemapper::None, 7.0), Vec3::ONE);
        for tonemapper in [
            Tonemapper::PbrNeutral,
            Tonemapper::Aces,
            Tonemapper::Agx,
            Tonemapper::Photographic,
        ] {
            assert!(gray(tonemapper, 1e6).min_element() > 0.95, "{tonemapper:?}");
        }
        near(Tonemapper::Agx.shown([f32::NAN; 3]), Vec3::ZERO);
        let named = Tonemapper::named("Photographic");
        assert_eq!(named, Some(Tonemapper::Photographic));
        assert_eq!(Tonemapper::named("Filmic"), None);
    }

    #[test]
    fn the_map_is_red_where_realtime_is_brighter() {
        let light = |of: [f32; 4]| Image {
            size: [4, 1],
            pixels: of.map(|of| [of; 3]).to_vec(),
        };
        let map = map(&light([2.0, 1.0, 0.5, 100.0]), &light([1.0; 4]));
        let [bright, same, dark, brightest] = map.pixels[..].try_into().expect("four pixels");
        assert!(
            bright[0] > bright[2] && dark[2] > dark[0],
            "{bright:?} {dark:?}"
        );
        assert_eq!(same, [0.0; 3]);
        assert_eq!(Vec3::from_array(brightest), map_color(STOPS));
    }

    #[test]
    fn pngs_hold_srgb_bytes() {
        let shown = Image {
            size: [1, 2],
            pixels: vec![[0.0, 0.214, 1.0], [0.5, 2.0, -1.0]],
        };
        let read = read_png(&png(&shown).expect("a PNG")).expect("its pixels");
        assert_eq!(read.size, shown.size);
        let bytes: Vec<u8> = read
            .pixels
            .as_flattened()
            .iter()
            .map(|&of| byte(of))
            .collect();
        assert_eq!(bytes, [0, 127, 255, 188, 255, 0]);
        assert!(read_png(b"not a PNG").is_err());
    }
}
