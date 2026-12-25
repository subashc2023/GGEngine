//! The view mode: what the game's view shows in place of its light, to see how it's made.
//!
//! The tool API's viewport and captures ask for it. It's one of two things:
//!
//! - A part of what lit shading takes or makes, which shading.slang's `lit` returns in place of its
//!   light.
//! - An image the frame makes, by debug name, which `shaders/view_mode.slang`'s pass writes into
//!   the view's own colors.
//!
//! [`adjusted`] says how each frame draws.

use std::mem::offset_of;
use std::ops::Range;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::{Result, label};
use gg_gpu::{ComputePipeline, Device, Frame, Graph, ImageId, ImageKind, PassId};

use crate::{Antialiasing, ColorGrading, Lens, RenderData, Tonemapper};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/view_mode.spv"));

/// A workgroup's side, in pixels: `GROUP` in `shaders/view_mode.slang`.
const GROUP: u32 = 8;

/// What the game's view shows in place of its light ([`RenderData::view_mode`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode<'a> {
    /// A part of what lit shading takes or makes, at each point models draw.
    Shading(Channel),
    /// An image the frame makes, by its debug name as RenderDoc shows it. The last image of that
    /// name shows:
    ///
    /// - Colors as they are, HDR ones through the tonemapper.
    /// - Depth as `1 + log2(depth) / 24`.
    /// - IDs and a visibility buffer as a color per value.
    /// - Motion and normals as [`Channel::Normal`] stores a normal.
    /// - A one-float pixel as its value.
    /// - Values as [`Channel`] says the view stores them.
    ///
    /// An image the frame doesn't make shows black, warning `renderer.no_image` once.
    Image(&'a str),
    /// The view's light as paths traced through its models find it: `samples` paths a pixel
    /// (`Some(n)` stops at `n.max(1)`; `None` accumulates until something the paths read changes,
    /// up to `u32::MAX`), each bouncing at most `bounces` times, shown like a light channel is.
    ///
    /// - It's light as it travels, the plain mean of its paths, as Cycles renders it: emitters
    ///   light what they face, and nothing is clamped or reweighted. `shaders/trace.slang` says
    ///   what it computes and leaves out.
    /// - `bounces` counts as Cycles' Max Bounces does: at 0, points are lit only straight from
    ///   emitters, lights and the sky. Smooth glass passes light then without counting, so what's
    ///   behind it is lit too, where Cycles shows it black. Each more adds the light that bounced
    ///   once more. [`TRACED_BOUNCES`](crate::TRACED_BOUNCES) loses a closed room of albedo 0.8
    ///   under 3% of its light.
    /// - Changing `bounces` starts tracing over; changing `samples` does not.
    /// - [`Renderer::path_traced`](crate::Renderer::path_traced) says how far it's got. Black,
    ///   warning `renderer.no_tracing` once, if the renderer traces nothing
    ///   ([`Tracing::Off`](crate::Tracing::Off)).
    PathTraced { samples: Option<u32>, bounces: u32 },
}

/// A digest of what decides the light [`ViewMode::PathTraced`] finds: the tracer's compiled
/// shaders, those that make the skies and masks it reads, and the code that feeds them, with
/// [`TRACED_BOUNCES`](crate::TRACED_BOUNCES).
///
/// Light traced and kept with it stays good while it does, for the same scene.
pub const TRACER: &str = env!("GG_TRACER");

/// An image a frame made that [`ViewMode::Image`] finds, as [`Renderer::images`] lists them.
///
/// It has its debug name, what it holds, which says how a view mode reads it, and its size in
/// pixels, which a view mode stretches over the view.
///
/// [`Renderer::images`]: crate::Renderer::images
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameImage {
    pub name: &'static str,
    pub kind: ImageKind,
    pub size: [u32; 2],
}

/// Lists into `images` the graph's own images added so far, in order, except those at the places
/// `unlisted`.
///
/// Each name is listed once, at its first place, as its last image, because a view mode finds the
/// last image. It scans the images listed for each of the tens of images a frame makes. It does so
/// only in a frame asked to list them.
pub(crate) fn list(images: &mut Vec<FrameImage>, graph: &Graph, unlisted: Range<usize>) {
    let listed = graph.images().enumerate();
    let listed = listed.filter(|(i, _)| !unlisted.contains(i));
    for (_, (name, kind, size)) in listed {
        let image = FrameImage { name, kind, size };
        match images.iter_mut().find(|listed| listed.name == name) {
            Some(listed) => *listed = image,
            None => images.push(image),
        }
    }
}

/// A part of what lit shading takes or makes, returned in place of its light:
///
/// - Colors as they are.
/// - Values from 0 to 1, a normal's axes taken from -1..1 to 0..1, as the view's 8-bit sRGB image
///   stores them, as bytes over 255.
/// - Light, exposed, without the haze, which the tonemapper maps.
///
/// An unlit material shows its base color, and black for the rest, because it doesn't read them.
/// So do sprites, circles and glyphs. Particles don't draw, as `shading` says. Lines, grids and
/// the canvas draw their light.
///
/// mesh.slang's `VIEW_MODE_` constants number the channels, like `Channel::index` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// Its texture's, vertices' and factor's. A specular-glossiness material's diffuse color.
    BaseColor = 1,
    /// Which way it faces in the world, as shading turns it, including its normal map.
    Normal,
    /// Which way it faces before its normal map.
    VertexNormal,
    /// 0 for a specular-glossiness material.
    Metallic,
    /// As shading takes it, from 0.045, widened where the normal turns across the pixel.
    Roughness,
    /// The share of light from all around that reaches it: its occlusion map's and the view's
    /// ambient occlusion's.
    Occlusion,
    /// The light it gives off.
    Emissive,
    /// What it reflects head-on. For a metallic-roughness material, 0.04 mixed with its base color
    /// by how metallic it is. For a specular-glossiness material, its specular color.
    SpecularColor,
    /// The frame's lights' shading, shadows and all.
    DirectLight,
    /// The light from all around, diffused and reflected: the sky's, and bounce light's probes' where
    /// the view takes them, as occlusion darkens it and the view's reflections replace it.
    SkyLight,
    /// The view's reflections, as much as replaces the sky's specular light.
    Reflection,
    /// Diffused light: the frame's lights' and the sky's.
    DiffuseLight,
    /// Reflected light: the frame's lights' highlights, the sky's specular light and the view's
    /// reflections.
    SpecularLight,
    /// Indirect diffuse and specular light from bounce light's probes
    /// ([`BounceLight`](crate::BounceLight)), darkened by occlusion and excluding direct sky light.
    /// Black where the view takes none.
    BounceLight,
    /// The view's reflection as traced, before its blur: the light its ray found times its trust.
    /// It covers every opaque point, at any roughness.
    TracedReflection,
    /// Why each opaque point's reflection ray found what it did, or nothing, by color:
    ///
    /// - Red: how far behind what's there it passed. Green: its trust. A trusted hit is green.
    /// - Orange: found where the frame before didn't show, or what hid it then. The ray reads that
    ///   frame's colors.
    /// - Magenta: found from behind a surface no back face bounds.
    /// - Gray: found nothing opaque.
    /// - Yellow: found its own surface, within 2 pixels.
    /// - Cyan: turned back toward the view.
    /// - Navy: passed its reach. Blue: left the view. White: took its last step.
    /// - Black: nothing opaque, or the view has no reflections.
    ReflectionRays,
}

impl Channel {
    /// Its number in mesh.slang's `VIEW_MODE_` constants, which the frame's data carries. Numbers
    /// start from 1, because 0 is the view's light.
    pub(crate) fn index(self) -> u32 {
        self as u32
    }

    /// Whether it's light, which the tonemapper maps, rather than a color or a value.
    fn light(self) -> bool {
        matches!(
            self,
            Self::DirectLight
                | Self::SkyLight
                | Self::Reflection
                | Self::DiffuseLight
                | Self::SpecularLight
                | Self::BounceLight
                | Self::TracedReflection
        )
    }

    /// Whether this channel displays light from bounce light's probes.
    pub(crate) fn uses_bounce_light(self) -> bool {
        matches!(
            self,
            Self::SkyLight | Self::DiffuseLight | Self::SpecularLight | Self::BounceLight
        )
    }
}

const _: () = {
    assert!(Channel::BounceLight as u32 == 14);
    assert!(Channel::TracedReflection as u32 == 15);
    assert!(Channel::ReflectionRays as u32 == 16);
};

/// `data` as a frame renders it to show something in place of the view's light, as
/// [`RenderData::view_mode`] says.
///
/// Without antialiasing, each pixel shows as drawn at its center. A part of shading skips the
/// tonemapper unless it's light, so the view's sRGB image stores colors and values as they are. An
/// image comes from a frame drawn like the game's except for antialiasing, so the passes after the
/// view's make their images. What the player set to see by is left out, so a tool reads colors and
/// values as they are.
pub(crate) fn adjusted(data: RenderData<'_>) -> RenderData<'_> {
    match data.view_mode {
        None => data,
        Some(ViewMode::Image(_)) => RenderData {
            antialiasing: Antialiasing::None,
            display: data.display.unadjusted(),
            ..data
        },
        Some(mode @ (ViewMode::Shading(_) | ViewMode::PathTraced { .. })) => RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            tonemapper: match mode {
                ViewMode::Shading(channel) if !channel.light() => Tonemapper::None,
                _ => data.tonemapper,
            },
            antialiasing: Antialiasing::None,
            bloom: 0.0,
            color_grading: ColorGrading::IDENTITY,
            fog: None,
            depth_of_field: None,
            motion_blur: None,
            lens: Lens::NONE,
            view_blur: 0.0,
            display: data.display.unadjusted(),
            ..data
        },
    }
}

/// Whether `view_mode` is a part of shading, which shows only what models draw.
///
/// The view draws no sky and no particles in it, because neither is a surface with a material.
/// Particles are still born, so they show as they would once the view shows its light again.
/// Sprites, circles and glyphs show as an unlit material does.
pub(crate) fn shading(view_mode: Option<ViewMode<'_>>) -> bool {
    matches!(view_mode, Some(ViewMode::Shading(_)))
}

/// What the pass pushes: `Push` in `shaders/view_mode.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct ViewModePush {
    size: [u32; 2],
    source: u32,
    kind: u32,
    target: u32,
    unused: u32,
}

const _: () = {
    assert!(size_of::<ViewModePush>() <= 128);
    assert!(size_of::<ViewModePush>() == 24);
    assert!(offset_of!(ViewModePush, size) == 0);
    assert!(offset_of!(ViewModePush, source) == 8);
    assert!(offset_of!(ViewModePush, kind) == 12);
    assert!(offset_of!(ViewModePush, target) == 16);
    assert!(offset_of!(ViewModePush, unused) == 20);
};

/// `kind`'s number, as `shaders/view_mode.slang` has it. 0 is none.
fn kind(kind: ImageKind) -> u32 {
    match kind {
        ImageKind::Color | ImageKind::Lit => 1,
        ImageKind::Hdr => 2,
        ImageKind::Ids => 3,
        ImageKind::Motion => 4,
        ImageKind::Visibility => 5,
        ImageKind::Depth => 6,
        ImageKind::Scalar => 7,
        ImageKind::Normals => 8,
    }
}

/// What shows an image the frame makes in the game's view.
pub(crate) struct ViewModePass {
    pipeline: ComputePipeline,
}

/// A frame's view mode pass: the pass in its graph, the view's size, the image shown and its kind
/// if the frame makes it, and what the pass writes, which the view shows.
pub(crate) struct Plan {
    pass: PassId,
    size: [u32; 2],
    source: Option<(ImageId, ImageKind)>,
    shown: ImageId,
}

impl Plan {
    pub(crate) fn shown(&self) -> ImageId {
        self.shown
    }

    /// The tonemapper the view shows through. It's `tonemapper`, the frame's, for HDR colors,
    /// because they're light. It's none for the rest.
    pub(crate) fn tonemapper(&self, tonemapper: Tonemapper) -> Tonemapper {
        match self.source {
            Some((_, ImageKind::Hdr)) => tonemapper,
            _ => Tonemapper::None,
        }
    }
}

impl ViewModePass {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        Ok(Self {
            pipeline: ComputePipeline::new(device, "view mode", SPIRV, c"view_mode_main")?,
        })
    }

    /// Declares in `graph` the pass showing `source` by its kind, into colors of the view's own of
    /// `size` pixels.
    ///
    /// `source` is the graph's last image of that name so far. The pass shows black if there's
    /// none.
    pub(crate) fn plan(
        graph: &mut Graph,
        source: Option<(ImageId, ImageKind)>,
        size: [u32; 2],
    ) -> Plan {
        let shown = graph.hdr("view shown", size);
        let pass = graph.compute(label!("view mode"));
        let pass = match source {
            Some((image, _)) => pass.sample(image),
            None => pass,
        };
        Plan {
            pass: pass.overwrite(shown).add(),
            size,
            source,
            shown,
        }
    }

    /// Records `plan`'s pass.
    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &Plan) {
        let mut pass = frame.compute(plan.pass);
        let (source, kind) = plan.source.map_or((0, 0), |(image, image_kind)| {
            (pass.sampled(image), kind(image_kind))
        });
        let push = ViewModePush {
            size: plan.size,
            source,
            kind,
            target: pass.storage(plan.shown, 0),
            unused: 0,
        };
        pass.set_pipeline(&self.pipeline);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name the graph has twice is listed once, at its first place, as its last image, which a
    /// view mode finds. A target has no name, so it isn't listed. Nor are images at the places left
    /// out.
    #[test]
    fn a_name_twice_is_listed_once_as_the_last_of_it() {
        let mut graph = Graph::default();
        graph.target(0);
        graph.depth("depth", [4, 4]);
        graph.ids("ids", [4, 4]);
        graph.depth("depth", [2, 2]);
        graph.hdr("resolved", [4, 4]);
        let mut images = Vec::new();
        list(&mut images, &graph, 3..4);
        let want = [
            FrameImage {
                name: "depth",
                kind: ImageKind::Depth,
                size: [2, 2],
            },
            FrameImage {
                name: "ids",
                kind: ImageKind::Ids,
                size: [4, 4],
            },
        ];
        assert_eq!(images, want);
    }
}
