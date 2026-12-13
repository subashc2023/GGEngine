//! How a target's pixels stand for light: sRGB's 8 bits, or an HDR display's light past white.

use ash::vk;

use crate::{ColorImage, Format};

/// How the pixels of a swapchain, or of an offscreen image, stand for light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpace {
    /// Linear sRGB from 0 to 1, which the target encodes as it's written.
    Srgb,
    /// scRGB: linear light in sRGB's primaries, as 16-bit floats, past 1 too.
    ///
    /// 1 is [`SCRGB_ONE`](Self::SCRGB_ONE) nits. Blends add light, as in an sRGB target.
    ScRgb,
    /// HDR10: light in Rec. 2020's primaries, encoded by SMPTE ST 2084 (PQ) in 10 bits a channel.
    ///
    /// Shaders encode it themselves, because no format does. So blends mix encoded values.
    Hdr10,
}

impl ColorSpace {
    /// What scRGB's 1 is, in nits.
    ///
    /// - It's IEC 61966-2-2's 80 except on macOS, as Windows and Wayland's compositors take it.
    /// - macOS shows 1 as the desktop's own white, which the player's brightness keys set. No value
    ///   is absolute there. 1 stands for BT.2408's reference white, so white at that level shows as
    ///   the desktop's.
    pub const SCRGB_ONE: f32 = if cfg!(target_os = "macos") {
        203.0
    } else {
        80.0
    };

    /// An offscreen image's format in this color space.
    pub(crate) const fn image_format(self) -> Format {
        match self {
            Self::Srgb => ColorImage::FORMAT,
            Self::ScRgb => Format::HDR,
            Self::Hdr10 => Format::new(vk::Format::A2B10G10R10_UNORM_PACK32),
        }
    }
}

/// What an HDR swapchain's frames hold, in nits, for
/// [`Swapchain::set_hdr`](crate::Swapchain::set_hdr).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrLight {
    /// What SDR's white shows at, which frames average at most.
    pub paper_white: f32,
    /// The brightest.
    pub peak: f32,
    /// What the display is told the brightest is: usually `peak`.
    ///
    /// Some displays tone-map by what they're told. Told more than their own peak, they dim the
    /// light that sets the peak, which then never clips. Told their own, they show light as it is up
    /// to there.
    pub told: f32,
}

impl HdrLight {
    /// The metadata that tells a display what the frames hold (SMPTE ST 2086, CTA-861.3).
    pub(crate) fn metadata(self) -> vk::HdrMetadataEXT<'static> {
        let xy = |x, y| vk::XYColorEXT { x, y };
        // sRGB's primaries and white, because every color drawn is within them.
        vk::HdrMetadataEXT::default()
            .display_primary_red(xy(0.64, 0.33))
            .display_primary_green(xy(0.3, 0.6))
            .display_primary_blue(xy(0.15, 0.06))
            .white_point(xy(0.3127, 0.329))
            .max_luminance(self.told)
            .min_luminance(0.0)
            .max_content_light_level(self.told)
            .max_frame_average_light_level(self.paper_white.min(self.told))
    }
}

/// The surface format to present HDR in, of those a surface offers, if any.
///
/// scRGB comes first on every platform, and HDR10 where a surface lacks it:
///
/// - The UI blends over the frame as light in scRGB. HDR10 would blend PQ's encoded values.
/// - scRGB's floats need no dither, and its 0 is black exactly.
/// - macOS: KosmicKrisp lets a layer past SDR's white (`wantsExtendedDynamicRangeContent`) only in
///   scRGB. It offers HDR10 too, but clips it at white.
/// - Windows: its compositor blends the desktop in scRGB, so frames reach it unconverted. HDR10
///   would halve their memory.
/// - Linux: Wayland compositors may offer only HDR10.
pub(crate) fn hdr_format(formats: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
    let wanted = [
        (
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT,
        ),
        (
            vk::Format::A2B10G10R10_UNORM_PACK32,
            vk::ColorSpaceKHR::HDR10_ST2084_EXT,
        ),
        (
            vk::Format::A2R10G10B10_UNORM_PACK32,
            vk::ColorSpaceKHR::HDR10_ST2084_EXT,
        ),
    ];
    (wanted.into_iter())
        .map(|(format, color_space)| vk::SurfaceFormatKHR {
            format,
            color_space,
        })
        .find(|wanted| formats.contains(wanted))
}

/// The SDR format to present in, of those a surface offers.
///
/// It prefers 8-bit BGRA or RGBA in sRGB, which desktop drivers offer for windows, then any format
/// in sRGB's color space, then the first.
pub(crate) fn sdr_format(formats: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
    let mut srgb =
        (formats.iter()).filter(|format| format.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR);
    srgb.clone()
        .find(|format| {
            matches!(
                format.format,
                vk::Format::B8G8R8A8_SRGB | vk::Format::R8G8B8A8_SRGB
            )
        })
        .or_else(|| srgb.next())
        .or(formats.first())
        .copied()
}

/// How a surface format's pixels stand for light. Any that [`hdr_format`] doesn't pick is
/// [`ColorSpace::Srgb`].
pub(crate) fn color_space(format: vk::SurfaceFormatKHR) -> ColorSpace {
    match format.color_space {
        vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT => ColorSpace::ScRgb,
        vk::ColorSpaceKHR::HDR10_ST2084_EXT => ColorSpace::Hdr10,
        _ => ColorSpace::Srgb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SDR: vk::SurfaceFormatKHR = vk::SurfaceFormatKHR {
        format: vk::Format::B8G8R8A8_SRGB,
        color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
    };
    const SCRGB: vk::SurfaceFormatKHR = vk::SurfaceFormatKHR {
        format: vk::Format::R16G16B16A16_SFLOAT,
        color_space: vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT,
    };
    const HDR10: vk::SurfaceFormatKHR = vk::SurfaceFormatKHR {
        format: vk::Format::A2R10G10B10_UNORM_PACK32,
        color_space: vk::ColorSpaceKHR::HDR10_ST2084_EXT,
    };

    /// HDR is scRGB where the surface offers it, else HDR10, else none. SDR stays 8-bit sRGB
    /// whatever else is offered.
    #[test]
    fn hdr_presents_in_scrgb_then_hdr10() {
        // A driver that pairs each format with each color space also offers these, which hold no
        // HDR: 8 bits in a linear space, and floats in sRGB's.
        let crossed = [
            vk::SurfaceFormatKHR {
                color_space: vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT,
                ..SDR
            },
            vk::SurfaceFormatKHR {
                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
                ..SCRGB
            },
        ];
        let [eight_bits, floats] = crossed;
        for (offered, hdr) in [
            (vec![SDR], None),
            (vec![eight_bits, floats, SDR], None),
            (vec![SDR, HDR10], Some(HDR10)),
            (vec![eight_bits, HDR10, SDR, SCRGB], Some(SCRGB)),
        ] {
            assert_eq!(hdr_format(&offered), hdr, "{offered:?}");
            assert_eq!(sdr_format(&offered), Some(SDR), "{offered:?}");
        }
        // Without 8-bit sRGB, SDR takes another format of its color space before an HDR one.
        assert_eq!(sdr_format(&[HDR10, SCRGB, floats]), Some(floats));
        assert_eq!(sdr_format(&[]), None);
        assert_eq!(
            [SDR, SCRGB, HDR10].map(color_space),
            [ColorSpace::Srgb, ColorSpace::ScRgb, ColorSpace::Hdr10]
        );
    }

    /// A display is told `told` as the peak, and an average no brighter than it.
    #[test]
    fn the_metadata_says_the_told_peak_and_an_average_within_it() {
        let light = HdrLight {
            paper_white: 203.0,
            peak: 1000.0,
            told: 456.0,
        };
        let metadata = light.metadata();
        assert_eq!(metadata.max_luminance, 456.0);
        assert_eq!(metadata.max_content_light_level, 456.0);
        assert_eq!(metadata.max_frame_average_light_level, 203.0);
        let dim = HdrLight {
            told: 100.0,
            ..light
        };
        assert_eq!(dim.metadata().max_frame_average_light_level, 100.0);
    }
}
