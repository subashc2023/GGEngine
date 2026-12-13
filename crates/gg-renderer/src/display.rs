//! How the view reaches the player's display: SDR or HDR, as bright as the player sets, its colors
//! shifted for color blindness.
//!
//! The tonemap pass applies it, to the view and its canvas alike (`shaders/tonemap.slang`).

use gg_core::math;
use gg_gpu::{ColorSpace, HdrLight};

/// The least and most [`DisplayOutput::brightness`].
const BRIGHTNESS: [f32; 2] = [0.25, 4.0];

/// The most light PQ encodes, in nits.
const MOST_NITS: f32 = 10_000.0;

/// How the view and its canvas show on the player's display
/// ([`RenderData::display`](crate::RenderData::display)).
///
/// The default shows SDR, as rendered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayOutput {
    /// HDR, on a window whose display takes it ([`Renderer::hdr_supported`]). `None` shows SDR.
    ///
    /// Elsewhere it shows SDR, and goes to HDR once the window's display takes it.
    ///
    /// [`Renderer::hdr_supported`]: crate::Renderer::hdr_supported
    pub hdr: Option<Hdr>,
    /// The player's brightness, 1 for none. Above 1 brightens the mid-tones, below 1 darkens them.
    ///
    /// It raises each color's brightest channel to the power of 1 over it, and scales the others
    /// with that channel. So black stays 0, white stays 1, and hues stay. HDR's light past white
    /// stays too.
    ///
    /// It's from 0.25 to 4. Out of range clamps, and one that isn't finite is 1.
    pub brightness: f32,
    pub color_vision: ColorVision,
}

impl Default for DisplayOutput {
    fn default() -> Self {
        Self {
            hdr: None,
            brightness: 1.0,
            color_vision: ColorVision::Off,
        }
    }
}

/// An HDR display's light, as a player sets it.
///
/// Up to about three quarters of white, the view shows as in SDR, with SDR's white at
/// `paper_white`. Brighter light rolls off to `peak` rather than to white
/// ([`Tonemapper`](crate::Tonemapper)).
///
/// The canvas's white is the paper white too. What it draws past white shows brighter, up to
/// 10,000 nits and whatever the peak, as a picture to set the peak by needs. The display clips it.
///
/// Both are from 1 to 10,000 nits, and the peak no less than the paper white. Out of range clamps,
/// and one that isn't finite is the default's.
///
/// # Nits on macOS
///
/// macOS has no absolute light. Its white is as bright as the player's brightness keys set it, and
/// a display shows up to a multiple of that white, which changes with the brightness. So there:
///
/// - 203 nits stand for the desktop's white, and other light in proportion.
/// - The peak is what the display shows now, as the OS says
///   ([`Renderer::display_peak`](crate::Renderer::display_peak)), and `peak` is unused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hdr {
    /// What SDR's white and the canvas's show at, in nits. 203 by default (ITU-R BT.2408).
    pub paper_white: f32,
    /// The display's peak, in nits. 1,000 by default.
    pub peak: f32,
    /// What the display is told the frames' peak is.
    pub tells: Tells,
}

impl Default for Hdr {
    fn default() -> Self {
        Self {
            paper_white: 203.0,
            peak: 1_000.0,
            tells: Tells::Peak,
        }
    }
}

/// What an HDR display is told the frames' brightest light is ([`Hdr::tells`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tells {
    /// [`Hdr::peak`], which the frames roll off to.
    #[default]
    Peak,
    /// The display's own peak, where the OS says
    /// ([`Renderer::display_light`](crate::Renderer::display_light)), else [`Hdr::peak`].
    ///
    /// It's for a picture to set the peak by, whose light passes any peak. A display that
    /// tone-maps by what it's told then shows that light as it is up to its own peak, and clips it
    /// past there.
    Display,
}

impl Hdr {
    /// It with another peak.
    pub(crate) fn with_peak(self, peak: f32) -> Self {
        Self { peak, ..self }
    }

    /// Its light, within range. `display_peak` is the display's own peak, where the OS says.
    pub(crate) fn light(self, display_peak: Option<f32>) -> HdrLight {
        let default = Self::default();
        let or = |value: f32, default| if value.is_finite() { value } else { default };
        let paper_white = or(self.paper_white, default.paper_white).clamp(1.0, MOST_NITS);
        let peak = or(self.peak, default.peak).clamp(paper_white, MOST_NITS);
        let told = match (self.tells, display_peak) {
            (Tells::Display, Some(display)) if display.is_finite() => display.clamp(1.0, MOST_NITS),
            _ => peak,
        };
        HdrLight {
            paper_white,
            peak,
            told,
        }
    }
}

/// Shifts colors that one kind of color blindness confuses into ones it tells apart.
///
/// It corrects the view for an eye with that color blindness, rather than showing others what it
/// sees. Grays stay as they are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorVision {
    #[default]
    Off,
    /// No red cones: reds look dark, and like greens.
    Protanopia,
    /// No green cones, the most common: reds and greens look alike.
    Deuteranopia,
    /// No blue cones: blues look like greens, and yellows like pinks.
    Tritanopia,
}

impl ColorVision {
    /// In index order.
    pub const ALL: [Self; 4] = [
        Self::Off,
        Self::Protanopia,
        Self::Deuteranopia,
        Self::Tritanopia,
    ];

    /// Its index in [`ALL`](Self::ALL), which the tonemap shader tells it by.
    pub(crate) fn index(self) -> u32 {
        self as u32
    }
}

impl DisplayOutput {
    /// What the tonemap shader raises each color's brightest channel to the power of.
    pub(crate) fn exponent(&self) -> f32 {
        let [least, most] = BRIGHTNESS;
        if self.brightness.is_finite() {
            1.0 / self.brightness.clamp(least, most)
        } else {
            1.0
        }
    }

    /// It without what the player set to see by, for an image or a value a tool reads as it is.
    pub(crate) fn unadjusted(self) -> Self {
        Self {
            hdr: self.hdr,
            ..Self::default()
        }
    }
}

/// What light a target shows, for the passes that write colors into it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OutputLight {
    /// How its pixels stand for light: `OUTPUT_SRGB` and its like in `shaders/output.slang`.
    pub(crate) space: u32,
    /// What it shows SDR's white at: 1 in SDR, the value it holds in scRGB, and the share of
    /// [`MOST_NITS`] in HDR10.
    pub(crate) white: f32,
    /// The brightest light it shows, with SDR's white at 1: 1 in SDR.
    pub(crate) headroom: f32,
}

impl OutputLight {
    /// An image that encodes sRGB.
    pub(crate) const SDR: Self = Self {
        space: 0,
        white: 1.0,
        headroom: 1.0,
    };

    /// What a target of `color_space` shows, presenting `hdr` if it's HDR's.
    pub(crate) fn new(color_space: ColorSpace, hdr: Option<Hdr>) -> Self {
        let HdrLight {
            paper_white, peak, ..
        } = hdr.unwrap_or_default().light(None);
        let (space, white) = match color_space {
            ColorSpace::Srgb => return Self::SDR,
            ColorSpace::ScRgb => (1, paper_white / ColorSpace::SCRGB_ONE),
            ColorSpace::Hdr10 => (2, paper_white / MOST_NITS),
        };
        Self {
            space,
            white,
            headroom: peak / paper_white,
        }
    }

    pub(crate) fn hdr(&self) -> bool {
        self.space != Self::SDR.space
    }

    /// An image of floats, SDR's white at 1, that holds all this shows. A later pass writes it into
    /// the target.
    pub(crate) fn held(&self) -> Self {
        Self {
            space: 1,
            white: 1.0,
            ..*self
        }
    }

    /// `color`, linear RGBA, as a pass clears the target to it, which encodes nothing but sRGB.
    ///
    /// It shows up to SDR's white. `output_encoded` in `shaders/output.slang` encodes the same.
    pub(crate) fn cleared(&self, color: [f32; 4]) -> [f32; 4] {
        if !self.hdr() {
            return color;
        }
        let [r, g, b, a] = color;
        let [r, g, b] = [r, g, b].map(|channel| channel.clamp(0.0, 1.0) * self.white);
        let [r, g, b] = if self.space == 1 {
            [r, g, b]
        } else {
            [
                0.627_404 * r + 0.329_283 * g + 0.043_313 * b,
                0.069_097 * r + 0.919_541 * g + 0.011_362 * b,
                0.016_391 * r + 0.088_013 * g + 0.895_595 * b,
            ]
            .map(pq_encoded)
        };
        [r, g, b, a]
    }
}

/// SMPTE ST 2084's encoding (PQ) of `light`, whose 1 is [`MOST_NITS`]. 0 stays 0.
fn pq_encoded(light: f32) -> f32 {
    if light <= 0.0 {
        return 0.0;
    }
    let p = math::libm::powf(light, 0.159_301_76);
    let ratio = (0.835_937_5 + 18.851_563 * p) / (1.0 + 18.6875 * p);
    math::libm::powf(ratio, 78.84375)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings out of range clamp, those that aren't finite are the default's, and the peak is no
    /// less than the paper white. The display is told the peak.
    #[test]
    fn settings_out_of_range_clamp() {
        let light = |paper_white, peak| {
            let hdr = Hdr {
                paper_white,
                peak,
                tells: Tells::Peak,
            };
            let HdrLight {
                paper_white,
                peak,
                told,
            } = hdr.light(Some(456.0));
            assert_eq!(told, peak);
            [paper_white, peak]
        };
        assert_eq!(light(203.0, 1_000.0), [203.0, 1_000.0]);
        assert_eq!(light(300.0, 100.0), [300.0, 300.0]);
        assert_eq!(light(-5.0, f32::INFINITY), [1.0, 1_000.0]);
        assert_eq!(light(f32::NAN, 50_000.0), [203.0, 10_000.0]);
        let exponent = |brightness| {
            DisplayOutput {
                brightness,
                ..DisplayOutput::default()
            }
            .exponent()
        };
        assert_eq!(exponent(1.0), 1.0);
        assert_eq!(exponent(2.0), 0.5);
        assert_eq!(exponent(0.0), 4.0);
        assert_eq!(exponent(100.0), 0.25);
        assert_eq!(exponent(f32::NAN), 1.0);
    }

    /// A display told its own peak is told the OS's, where the OS says, and the frames' elsewhere.
    /// The frames' light stays as set.
    #[test]
    fn a_display_told_its_own_peak_is_told_the_oss() {
        let hdr = Hdr {
            tells: Tells::Display,
            ..Hdr::default()
        };
        let light = hdr.light(Some(456.0));
        assert_eq!(
            [light.paper_white, light.peak, light.told],
            [203.0, 1_000.0, 456.0]
        );
        assert_eq!(hdr.light(None).told, 1_000.0);
        assert_eq!(hdr.light(Some(f32::NAN)).told, 1_000.0);
        assert_eq!(hdr.light(Some(50_000.0)).told, MOST_NITS);
    }

    /// The clear color round the view shows at the paper white in each HDR space, and black at 0.
    /// PQ's codes are ST 2084's own: 0.5081 at 100 nits.
    #[test]
    fn clear_colors_are_encoded_for_the_target() {
        let hdr = Hdr {
            paper_white: 100.0,
            peak: 400.0,
            tells: Tells::Peak,
        };
        let of = |space| OutputLight::new(space, Some(hdr));
        let gray = [0.5, 0.5, 0.5, 1.0];
        assert_eq!(of(ColorSpace::Srgb).cleared(gray), gray);
        let scrgb = of(ColorSpace::ScRgb);
        assert_eq!(scrgb.headroom, 4.0);
        let half = 50.0 / ColorSpace::SCRGB_ONE;
        assert_eq!(scrgb.cleared(gray), [half, half, half, 1.0]);
        let [white, ..] = of(ColorSpace::Hdr10).cleared([7.0, 1.0, 1.0, 1.0]);
        assert!((white - 0.508_1).abs() < 1e-4, "100 nits encode to {white}");
        for space in [ColorSpace::Srgb, ColorSpace::ScRgb, ColorSpace::Hdr10] {
            let black = [0.0, 0.0, 0.0, 1.0];
            assert_eq!(of(space).cleared(black), black, "{space:?}");
        }
    }

    /// The shader's constants count the kinds of color blindness in [`ColorVision::ALL`]'s order.
    #[test]
    fn color_visions_index_in_order() {
        for (index, vision) in (0..).zip(ColorVision::ALL) {
            assert_eq!(vision.index(), index, "{vision:?}");
        }
    }
}
