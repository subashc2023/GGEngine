//! Math that gives the same bits on every CPU, because the simulation needs that.
//!
//! The types are glam's, built without SIMD and with libm's functions. Every crate and game uses
//! them through here, so all share one version. [`libm`] is a Rust port of musl's libm. It has the
//! float functions, such as `libm::sinf`, that std leaves to the platform's C library. clippy.toml
//! bans std's versions.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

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

/// `rotation`'s angles about X, Y and Z in radians, in glam's ZYX order, as field paths and the
/// Inspector give them. [`from_angles`] makes `rotation` of them.
///
/// Two sets of angles make each rotation. glam gives the one whose Y is within a quarter turn. This
/// gives the other where glam's X and Z are both past a quarter turn. So any yaw (Y) reads as it was
/// set while X and Z tilt less than a quarter turn each, and one set again turns nothing.
///
/// At a quarter turn of Y, X and Z turn about one axis, and Z has all of that turn. So X reads as 0
/// there, and each set of it turns the rotation again.
pub fn angles_of(rotation: Quat) -> [f32; 3] {
    // Angles at a quarter turn come back a little to either side of it.
    const NEAR: f32 = 1e-3;
    let (z, y, x) = rotation.to_euler(EulerRot::ZYX);
    let past = x.abs().min(z.abs()) > FRAC_PI_2 - NEAR && x.abs() + z.abs() > PI + NEAR;
    let angles = [x, y, z];
    if past { other_angles(angles) } else { angles }
}

/// The other angles about X, Y and Z that make the rotation `angles` do: X and Z half a turn on,
/// and Y mirrored about its quarter turn.
///
/// Of angles within half a turn either way, it gives such angles.
pub fn other_angles([x, y, z]: [f32; 3]) -> [f32; 3] {
    let half_on = |angle: f32| if angle > 0.0 { angle - PI } else { angle + PI };
    let mirrored = if y < 0.0 { -PI - y } else { PI - y };
    [half_on(x), mirrored, half_on(z)]
}

/// Of the two sets of angles that make `rotation`, the one nearer `to`.
pub fn angles_near(rotation: Quat, to: [f32; 3]) -> [f32; 3] {
    let read = angles_of(rotation);
    let other = other_angles(read);
    let off = |angles: &[f32; 3]| {
        (0..3)
            .map(|at| angle_apart(angles[at], to[at]))
            .sum::<f32>()
    };
    if off(&other) < off(&read) {
        other
    } else {
        read
    }
}

/// How far angle `a` is from `b` in radians, at most half a turn.
pub fn angle_apart(a: f32, b: f32) -> f32 {
    let off = (a - b).rem_euclid(TAU);
    off.min(TAU - off)
}

/// The rotation that `angles` about X, Y and Z in radians make, in glam's ZYX order.
pub fn from_angles([x, y, z]: [f32; 3]) -> Quat {
    Quat::from_euler(EulerRot::ZYX, z, y, x).normalize()
}

/// `rotation` with its angle about `axis` (0 for X, 1 for Y, 2 for Z) set to `angle` in radians and
/// the other two of [`angles_of`] kept.
pub fn with_angle(rotation: Quat, axis: usize, angle: f32) -> Quat {
    let mut angles = angles_of(rotation);
    angles[axis] = angle;
    from_angles(angles)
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

/// The sRGB-encoded value of `linear`, a linear light channel, by sRGB's transfer function.
///
/// The inverse of [`srgb_to_linear`], left unclamped so callers choose how to bound HDR values.
pub fn linear_to_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * libm::powf(linear, 1.0 / 2.4) - 0.055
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

/// The bits of the 16-bit float nearest `value`, and of two as near, the one whose last bit is 0.
///
/// From 65,520 on it's infinity, because the most a 16-bit float holds is 65,504.
pub fn to_half(value: f32) -> u16 {
    let sign = (value.to_bits() >> 16) as u16 & 0x8000;
    let value = value.abs();
    let half = if value.is_nan() {
        0x7e00
    } else if value >= 65520.0 {
        0x7c00
    } else if value < 1.0 / 16384.0 {
        // Subnormal, a count of 2^-24. That's what 0.5's last bit is worth, so the sum rounds to
        // it.
        ((value + 0.5).to_bits() - 0.5_f32.to_bits()) as u16
    } else {
        // The exponent counts from -15, not -127, and 13 bits of the mantissa go. Over half of the
        // last bit kept rounds up. Just half rounds up where that bit is 1.
        let bits = value.to_bits() - (112 << 23);
        ((bits + 0xfff + (bits >> 13 & 1)) >> 13) as u16
    };
    sign | half
}

/// The value of the 16-bit float whose bits are `half`.
pub fn from_half(half: u16) -> f32 {
    let magnitude = match half & 0x7fff {
        // Subnormal, a count of 2^-24.
        count @ ..0x400 => f32::from(count) / 16_777_216.0,
        0x7c00 => f32::INFINITY,
        0x7c01.. => f32::NAN,
        bits => f32::from_bits((u32::from(bits) << 13) + (112 << 23)),
    };
    if half & 0x8000 == 0 {
        magnitude
    } else {
        -magnitude
    }
}

/// Chris Wellons's lowbias32 hash: each bit of `x` flips about half the result's.
///
/// Tests, probes and demos scatter things with it, the same on every platform.
#[inline]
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

    /// Each 16-bit float comes back from its value. A value between two goes to the nearer, or to
    /// the even one from halfway.
    #[test]
    fn values_go_to_the_nearest_16_bit_float() {
        for half in 0..0x7c00 {
            let (value, next) = (from_half(half), from_half(half + 1));
            assert_eq!((to_half(value), to_half(-value)), (half, half | 0x8000));
            // Past the last comes 65,536, which is infinity.
            let next = next.min(65536.0);
            assert!(value < next, "{half:#x}");
            let halfway = (value + next) / 2.0;
            let even = half + (half & 1);
            let around = [halfway.next_down(), halfway, halfway.next_up()];
            assert_eq!(
                around.map(to_half),
                [half, even, half + 1],
                "{value} to {next}"
            );
        }
        let known = [
            (1.0, 0x3c00),
            (-2.0, 0xc000),
            (65504.0, 0x7bff),
            (0.333_251_95, 0x3555),
        ];
        for (value, half) in known {
            assert_eq!((to_half(value), from_half(half)), (half, value));
        }
        assert_eq!(
            (to_half(f32::MAX), to_half(f32::NEG_INFINITY)),
            (0x7c00, 0xfc00)
        );
        assert!(from_half(to_half(f32::NAN)).is_nan());
    }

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

    /// sRGB encode and decode invert each other across the linear toe and power curve.
    #[test]
    fn srgb_encode_inverts_decode() {
        assert_eq!(linear_to_srgb(0.0), 0.0);
        assert!((linear_to_srgb(1.0) - 1.0).abs() < 1e-6);
        assert!((linear_to_srgb(0.003_130_8) - 0.040_449_936).abs() < 1e-6);
        assert!((linear_to_srgb(0.5) - 0.735_356_9).abs() < 1e-6);
        for byte in 0..=255u8 {
            let encoded = f32::from(byte) / 255.0;
            let round_trip = linear_to_srgb(srgb_to_linear(encoded));
            assert!(
                (round_trip - encoded).abs() < 1e-5,
                "byte {byte}: {round_trip} != {encoded}"
            );
        }
    }
}
