//! Tonemapping: maps the view's HDR colors into 0 to 1, and lays the canvas over them.
//!
//! It dithers against banding in the target's 8 bits. The canvas isn't tonemapped, so a game's UI
//! shows its colors as given, under any tonemapper.

use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_gpu::{Blend, ColorImage, Device, Format, GraphicsDesc, Pass, Pipeline};

use crate::Viewport;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tonemap.spv"));

/// How the view's HDR linear RGB maps into 0 to 1, as
/// [`RenderData::tonemapper`](crate::RenderData::tonemapper) picks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tonemapper {
    /// Khronos PBR Neutral: base colors up to about 0.76 show as they are, less a dielectric's 0.04
    /// reflection. So glTF materials keep their colors. Brighter light rolls off toward white,
    /// slightly desaturated.
    #[default]
    PbrNeutral,
    /// ACES, as Stephen Hill fitted its reference rendering and output transforms. It gives the
    /// film look: more contrast, darker mid-tones, shifted hues, saturated highlights.
    Aces,
    /// AgX, Blender's default since 4.0, like three.js has it. Very bright saturated light doesn't
    /// clip to its primaries, but every color shifts a little.
    Agx,
    /// Each channel clamped to 0 to 1, undithered. A world without an environment shows this.
    None,
}

impl Tonemapper {
    /// In index order.
    pub const ALL: [Self; 4] = [Self::PbrNeutral, Self::Aces, Self::Agx, Self::None];

    /// Its index in [`ALL`](Self::ALL), which the tonemap shader switches on.
    pub fn index(self) -> u32 {
        match self {
            Self::PbrNeutral => 0,
            Self::Aces => 1,
            Self::Agx => 2,
            Self::None => 3,
        }
    }
}

/// The canvas's index when there's none: `NO_CANVAS` in `shaders/tonemap.slang`.
const NO_CANVAS: u32 = u32::MAX;

/// Maps the view's HDR colors into 0 to 1, pixel for pixel, and lays its canvas over them.
///
/// It draws into the view's image, of [`ColorImage::FORMAT`], or straight into the frame's output,
/// where the view shows. The second saves writing and reading the image where nothing else reads
/// it.
pub(crate) struct TonemapPass {
    pipeline: Pipeline,
    /// Into the output, unless the output's format is the image's.
    output: Option<Pipeline>,
}

impl TonemapPass {
    /// A pass into the view's image and into an output of `format`.
    pub(crate) fn new(device: &Arc<Device>, format: Format) -> Result<Self> {
        let made = |name, format| {
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name,
                    spirv: SPIRV,
                    vertex: c"vertex_main",
                    mesh: None,
                    fragment: Some(c"fragment_main"),
                    format,
                    blend: Blend::Opaque,
                    depth_write: false,
                    ids_write: false,
                    depth_bias: 0.0,
                    depth_clamp: false,
                },
            )
        };
        let pipeline = made("tonemap", ColorImage::FORMAT)?;
        let output = (format != ColorImage::FORMAT)
            .then(|| made("tonemap into output", format))
            .transpose()?;
        Ok(Self { pipeline, output })
    }

    /// Draws the view's colors over the whole target, mapped by `tonemapper`, with the canvas's
    /// colors over them.
    ///
    /// `colors` and `canvas` are bindless indices, from [`Pass::sampled`]. The colors are
    /// dithered unless `tonemapper` is [`Tonemapper::None`].
    ///
    /// # Panics
    ///
    /// - If the pass's target isn't of [`ColorImage::FORMAT`], without IDs or a depth image.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        colors: u32,
        canvas: Option<u32>,
        tonemapper: Tonemapper,
    ) {
        pass.set_pipeline(&self.pipeline);
        push(pass, [0, 0], colors, canvas, tonemapper);
    }

    /// Draws as [`draw`](Self::draw) does, into `viewport` of the frame's output, each of the
    /// view's pixels onto one of the output's.
    ///
    /// # Panics
    ///
    /// - If the pass's target isn't of the output's format.
    /// - If `viewport` has no area.
    pub(crate) fn draw_view(
        &self,
        pass: &mut Pass<'_, '_>,
        viewport: Viewport,
        colors: u32,
        canvas: Option<u32>,
        tonemapper: Tonemapper,
    ) {
        pass.set_viewport(viewport.origin, viewport.size);
        pass.set_pipeline(self.output.as_ref().unwrap_or(&self.pipeline));
        push(pass, viewport.origin, colors, canvas, tonemapper);
    }
}

/// Pushes the tonemapping's constants, for a view whose top left is at `origin` in the target,
/// and draws.
fn push(
    pass: &mut Pass<'_, '_>,
    origin: [u32; 2],
    colors: u32,
    canvas: Option<u32>,
    tonemapper: Tonemapper,
) {
    let push = TonemapPush {
        origin,
        image: colors,
        tonemapper: tonemapper.index(),
        canvas: canvas.unwrap_or(NO_CANVAS),
    };
    pass.push_constants(bytemuck::bytes_of(&push));
    pass.draw(3, 1);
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
}
