//! Tonemapping: maps the view's HDR colors into what the display shows, and lays the canvas over
//! them.
//!
//! It then applies what the player set to see by ([`DisplayOutput`]), and dithers against banding
//! in the target's bits. The canvas isn't tonemapped, so a game's UI shows its colors as given,
//! under any tonemapper. Its light past white shows in HDR as it's drawn, past the peak too
//! ([`Hdr`](crate::Hdr)).
//!
//! Before all that, it sharpens the view's colors where the upscale pass drew them
//! ([`upscale::SHARPNESS`](crate::upscale::SHARPNESS)), blends the bloom into them where bloom's
//! last pass doesn't ([`Late`]), and grades them where the view's color grading isn't the identity
//! ([`ColorGrading`](crate::ColorGrading)).

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_gpu::{Blend, Device, Format, GraphicsDesc, ImageId, Pass, Pipeline};

use crate::Viewport;
use crate::bloom::Late;
use crate::display::{DisplayOutput, OutputLight};
use crate::pipelines::Pipelines;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tonemap.spv"));

/// How the view's HDR linear RGB maps into 0 to 1, as
/// [`RenderData::tonemapper`](crate::RenderData::tonemapper) picks.
///
/// On an HDR display, 1 shows at the paper white, and highlights roll off to the display's peak
/// rather than to 1 ([`Hdr`](crate::Hdr)). What shows darker maps as in SDR: up to 0.76 for
/// [`PbrNeutral`](Self::PbrNeutral), about 0.6 for [`Aces`](Self::Aces) and [`Agx`](Self::Agx), and
/// 0.44 for [`Photographic`](Self::Photographic).
///
/// Middle gray, 0.18, shows as 0.14 through [`PbrNeutral`](Self::PbrNeutral), as itself through
/// [`Photographic`](Self::Photographic), and as 0.21 through [`Aces`](Self::Aces) and
/// [`Agx`](Self::Agx).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tonemapper {
    /// Khronos PBR Neutral: base colors up to about 0.76 show as they are, less a dielectric's 0.04
    /// reflection. So glTF materials keep their colors. Brighter light rolls off toward white,
    /// slightly desaturated. Shade loses detail and gains saturation: light of 0.02 shows as 0.0025.
    #[default]
    PbrNeutral,
    /// ACES, as Stephen Hill fitted its reference rendering and output transforms. It gives the
    /// film look: more contrast, darker shade, shifted hues, saturated highlights.
    Aces,
    /// AgX, Blender's default since 4.0, like three.js has it. Very bright saturated light doesn't
    /// clip to its primaries, but every color shifts a little.
    Agx,
    /// A photograph's look, after Gran Turismo 7's tonemapping, for worlds lit like real places.
    /// Shade keeps its detail, colors keep their hue and saturation, and highlights whiten as they
    /// roll off.
    Photographic,
    /// Each channel clamped to 0 to 1. A world without an environment shows this.
    ///
    /// It dithers only what the canvas covers and a blurred view. Colors of 8 bits stay exact where
    /// an opaque canvas shows them, so flat UI and pixel art do. An HDR display clamps at its peak
    /// instead: colors up to 1 show as in SDR, and light past 1 shows brighter than white.
    None,
}

impl Tonemapper {
    /// In index order.
    pub const ALL: [Self; 5] = [
        Self::PbrNeutral,
        Self::Aces,
        Self::Agx,
        Self::Photographic,
        Self::None,
    ];

    /// Its index in [`ALL`](Self::ALL), which the tonemap shader switches on.
    pub fn index(self) -> u32 {
        match self {
            Self::PbrNeutral => 0,
            Self::Aces => 1,
            Self::Agx => 2,
            Self::Photographic => 3,
            Self::None => 4,
        }
    }
}

/// The view's colors index when there's none: `NO_IMAGE` in `shaders/tonemap.slang`.
const NO_IMAGE: u32 = u32::MAX;

/// The canvas's index when there's none: `NO_CANVAS` in `shaders/tonemap.slang`.
const NO_CANVAS: u32 = u32::MAX;

/// The bloom's level when none blends in: `NO_BLOOM` in `shaders/tonemap.slang`.
const NO_BLOOM: u32 = u32::MAX;

/// What the tonemapping reads of a view, in its frame's graph.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sources {
    /// The view's colors after all its passes, an image shown in their place, or `None` when
    /// drawing the canvas without a world.
    pub(crate) colors: Option<ImageId>,
    /// The canvas's colors, laid over the view's.
    pub(crate) canvas: Option<ImageId>,
    /// The bloom blended into the view's colors first, where bloom's last pass doesn't run.
    pub(crate) bloom: Option<Late>,
}

impl Sources {
    /// The images a pass that tonemaps them samples.
    pub(crate) fn images(&self) -> impl Iterator<Item = ImageId> + use<> {
        let bloom = self.bloom.map(|bloom| bloom.level);
        [self.colors, self.canvas, bloom].into_iter().flatten()
    }
}

/// How the view's colors and canvas show, in any target.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    pub(crate) tonemapper: Tonemapper,
    /// Whether the view is blurred, so it's dithered under [`Tonemapper::None`] too.
    pub(crate) blurred: bool,
    /// What the player set. The target says whether it shows HDR.
    pub(crate) display: DisplayOutput,
    /// How far the view's colors are sharpened before they're tonemapped, from 0 to 1
    /// ([`upscale::SHARPNESS`](crate::upscale::SHARPNESS)). 0 leaves them as drawn.
    pub(crate) sharpness: f32,
    /// 16-byte-aligned device address of [`ColorGradingData`](crate::color_grading::ColorGradingData),
    /// or 0 when ungraded.
    pub(crate) grading: u64,
}

/// Maps the view's HDR colors into a target's light, pixel for pixel, and lays its canvas over
/// them.
///
/// It draws into an image of the view's, or straight into the frame's output, where the view shows.
/// The second saves writing and reading the image where nothing else reads it.
pub(crate) struct TonemapPass {
    pipelines: Pipelines,
}

impl TonemapPass {
    /// A pass into an output of `format`. Other formats are built lazily with [`make`](Self::make)
    /// and installed with [`insert`](Self::insert).
    pub(crate) fn new(device: &Arc<Device>, format: Format) -> Result<Self> {
        let mut pipelines = Pipelines::new(device, |format| {
            GraphicsDesc::new("tonemap", SPIRV, c"fragment_main", format, Blend::Opaque)
        });
        pipelines.prepare(format)?;
        Ok(Self { pipelines })
    }

    /// Whether a pipeline for targets of `format` has been built.
    pub(crate) fn has(&self, format: Format) -> bool {
        self.pipelines.has(format)
    }

    /// Builds a pipeline for targets of `format` on a worker thread.
    pub(crate) fn make(&self, format: Format) -> Result<Pipeline> {
        self.pipelines.make(format)
    }

    /// Installs a pipeline built by [`make`](Self::make) for `format`.
    pub(crate) fn insert(&mut self, format: Format, pipeline: Pipeline) {
        self.pipelines.insert(format, pipeline);
    }

    /// Draws `sources`, the view's colors with the canvas's over them, as `look` says, each of the
    /// view's pixels onto one of the target's, which shows `light`.
    ///
    /// They go into `viewport` of the target, or over all of it without one. `pass` samples
    /// [`Sources::images`].
    ///
    /// # Panics
    ///
    /// - If it wasn't readied for the target's format.
    /// - If `viewport` has no area.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        viewport: Option<Viewport>,
        sources: Sources,
        look: Look,
        light: OutputLight,
    ) {
        if let Some(viewport) = viewport {
            pass.set_viewport(viewport.origin, viewport.size);
        }
        pass.set_pipeline(self.pipelines.of(pass.format()));
        let bloom = sources.bloom;
        let push = TonemapPush {
            origin: viewport.map_or([0, 0], |viewport| viewport.origin),
            image: sources
                .colors
                .map_or(NO_IMAGE, |colors| pass.sampled(colors)),
            tonemapper: look.tonemapper.index(),
            canvas: (sources.canvas).map_or(NO_CANVAS, |canvas| pass.sampled(canvas)),
            blurred: look.blurred.into(),
            space: light.space,
            white: light.white,
            headroom: light.headroom,
            exponent: look.display.exponent(),
            color_vision: look.display.color_vision.index(),
            bloom: bloom.map_or(NO_BLOOM, |bloom| pass.sampled(bloom.level)),
            bloom_size: bloom.map_or([0; 2], |bloom| bloom.size),
            bloom_share: bloom.map_or(0.0, |bloom| bloom.share),
            sharpness: look.sharpness,
            grading: look.grading,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.draw(3, 1);
    }
}

/// `Push` in `shaders/tonemap.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct TonemapPush {
    /// The view's top left in the target, in pixels.
    origin: [u32; 2],
    image: u32,
    /// The tonemapper's [`index`](Tonemapper::index).
    tonemapper: u32,
    /// The canvas's colors' index, or [`NO_CANVAS`].
    canvas: u32,
    blurred: u32,
    /// The target's [`OutputLight`].
    space: u32,
    white: f32,
    headroom: f32,
    /// The player's [`exponent`](DisplayOutput::exponent) and
    /// [color vision](crate::ColorVision::index).
    exponent: f32,
    color_vision: u32,
    /// The bloom's first level's index, or [`NO_BLOOM`]; its size; and the bloom's share.
    bloom: u32,
    bloom_size: [u32; 2],
    bloom_share: f32,
    sharpness: f32,
    /// 16-byte-aligned device address of `ColorGradingData`, or 0 when ungraded.
    grading: u64,
}

const _: () = {
    assert!(cfg!(target_endian = "little"));
    assert!(size_of::<TonemapPush>() <= 128);
    assert!(size_of::<TonemapPush>() == 72);
    assert!(offset_of!(TonemapPush, origin) == 0);
    assert!(offset_of!(TonemapPush, image) == 8);
    assert!(offset_of!(TonemapPush, bloom) == 44);
    assert!(offset_of!(TonemapPush, bloom_size) == 48);
    assert!(offset_of!(TonemapPush, bloom_share) == 56);
    assert!(offset_of!(TonemapPush, sharpness) == 60);
    assert!(offset_of!(TonemapPush, grading) == 64);
};
