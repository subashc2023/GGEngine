//! Math that gives the same bits on every CPU, because the simulation needs that.
//!
//! The types are glam's, built without SIMD and with libm's functions. Every crate and game uses
//! them through here, so all share one version. [`libm`] is a Rust port of musl's libm. It has the
//! float functions, such as `libm::sinf`, that std leaves to the platform's C library. clippy.toml
//! bans std's versions.

pub use glam::*;
pub use libm;

/// Converts `radians` to degrees by one multiplication on every platform.
///
/// `f32::to_degrees` doesn't promise one multiplication. The constant is core's, so the result
/// matches what `f32::to_degrees` gives today.
pub fn to_degrees(radians: f32) -> f32 {
    radians * 57.29578
}

/// Converts `degrees` to radians by one multiplication, like [`to_degrees`].
pub fn to_radians(degrees: f32) -> f32 {
    degrees * (std::f32::consts::PI / 180.0)
}

/// The linear value of `encoded`, a channel from 0 to 1 in sRGB's encoding, by sRGB's transfer
/// function.
///
/// Designs, palettes and CSS give colors in sRGB. The engine's colors are linear, so linear 0.5
/// shows as sRGB's 188, not 128.
pub fn srgb_to_linear(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        libm::powf((encoded + 0.055) / 1.055, 2.4)
    }
}

/// Linear RGBA from a color in sRGB, such as a design's, each channel from 0 to 1.
///
/// Alpha isn't encoded, so it stays as given.
pub fn srgb(red: f32, green: f32, blue: f32, alpha: f32) -> Vec4 {
    let [red, green, blue] = [red, green, blue].map(srgb_to_linear);
    Vec4::new(red, green, blue, alpha)
}

/// Linear RGBA from a hex color as CSS writes it, in sRGB: `#rgb`, `#rgba`, `#rrggbb` or
/// `#rrggbbaa`.
///
/// Alpha isn't encoded, so `80` is about half. Any other text is `None`.
pub fn hex(text: &str) -> Option<Vec4> {
    let digits = text.strip_prefix('#')?;
    if !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let (width, alpha) = match digits.len() {
        3 => (1, false),
        4 => (1, true),
        6 => (2, false),
        8 => (2, true),
        _ => return None,
    };
    let value = |at: usize| -> Option<f32> {
        let digits = digits.get(at * width..(at + 1) * width)?;
        let value = u8::from_str_radix(digits, 16).ok()?;
        // A short form's digit stands for itself twice: `f` for `ff`.
        let value = if width == 1 { value * 17 } else { value };
        Some(f32::from(value) / 255.0)
    };
    let alpha = if alpha { value(3)? } else { 1.0 };
    Some(srgb(value(0)?, value(1)?, value(2)?, alpha))
}

/// Chris Wellons's lowbias32 hash: each bit of `x` flips about half the result's.
///
/// Tests, probes and demos scatter things with it, the same on every platform.
pub fn lowbias32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hex colors decode by sRGB's transfer function, in all four forms, and alpha as given.
    #[test]
    fn hex_colors_are_srgb() {
        let yellow = hex("#ffd933").expect("a color");
        let expected = [1.0, 0.693_872, 0.033_104_76, 1.0];
        for (got, expected) in yellow.to_array().into_iter().zip(expected) {
            assert!((got - expected).abs() < 1e-5, "{yellow:?}");
        }
        assert_eq!(hex("#fff"), Some(Vec4::ONE));
        assert_eq!(hex("#ffff"), hex("#ffffffff"));
        assert_eq!(hex("#000000"), Some(Vec4::W));
        let half = hex("#ffffff80").expect("a color");
        assert_eq!(half.w, 128.0 / 255.0);
        // Mid gray is a fifth of the light, not half.
        let gray = srgb(0.5, 0.5, 0.5, 1.0);
        assert!((gray.x - 0.214_041_14).abs() < 1e-6, "{gray:?}");
        for bad in [
            "",
            "#",
            "ffffff",
            "#ffff_f",
            "#fffff",
            "#gggggg",
            "#ffffffffff",
            "#+fffff",
        ] {
            assert_eq!(hex(bad), None, "{bad:?}");
        }
    }
}
