//! Viewport settings, view modes, captures, frames, overlays, picking, and raycasting types.

use std::num::NonZeroU32;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What `capture` takes: the PNG's `path`, and more.
///
/// A `path` that ends in `.pfm` takes the view's light instead, unrounded: linear RGB in 32-bit
/// floats ([`crate::pfm`]).
///
/// - It's the light the tonemapping reads, times the exposure, before the canvas and the UI. It
///   leaves out the bloom, depth of field, motion blur, lens effects and color grading.
/// - The raster's and [`ViewMode::PathTraced`]'s are in the same units.
/// - Of the other view modes, it takes every one but [`ViewMode::Image`]: a part of shading, each
///   value linear.
/// - It's of the whole view. With `at`, `rect` or `most_side`, it's refused with
///   `api.bad_params`.
///
/// `path` is an absolute path in a directory that exists. Without it, the PNG goes in `captures`
/// beside the executable, named for the run, as `sandbox-4242-7.png`. The newest 32 there are kept,
/// and older ones are removed as each is written, except those a client named. With `at` and no
/// `path`, it writes nothing and answers only the pixel ([`Captured::pixel`]).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// A pixel of the view, `[x, y]` from its top left, like [`Pick::at`]: the one the position
    /// falls in.
    ///
    /// Negative or non-finite numbers are refused with `api.bad_params`.
    #[serde(default)]
    pub at: Option<[f64; 2]>,
    /// For a pixel alone (`at` without `path`, `rect` or `most_side`), answer a
    /// [sample](crate::pixel::Sample) with the view this frame drew.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<crate::pixel::Probe>,
    /// Whether to capture the view as the game shows it on its own.
    ///
    /// That is through its own viewpoint, without the viewport's outline, grid or colliders, in a
    /// frame not published to a view's memory. Without it, the capture is the view as shown, with
    /// the viewport's settings.
    #[serde(default)]
    pub own: bool,
    /// What to show in place of the view's light ([`ViewMode`]), over the viewport's.
    ///
    /// It shows in a frame not published to a view's memory. Without it, the capture shows the
    /// viewport's, unless `own`. Pausing stops ticks but still allows edits.
    #[serde(default)]
    pub view_mode: Option<ViewMode>,
    /// The part of the view the PNG keeps, `[x, y, width, height]` in pixels from its top left,
    /// like [`Frames::rect`].
    ///
    /// `at` stays a pixel of the whole view. A rect of no area is refused with `api.bad_params`,
    /// and one with none of the view fails with `api.no_view`. Left out when `None`, so an engine
    /// older than it takes the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<[u32; 4]>,
    /// The most pixels the PNG's longer side has: a larger view, or `rect`, is scaled down to it,
    /// keeping its shape, each pixel the mean of those it covers.
    ///
    /// 0 is refused with `api.bad_params`. Left out when `None`, like `rect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub most_side: Option<u32>,
    /// The paths a pixel to wait for, where the view shows [`ViewMode::PathTraced`], in place of
    /// [`PATH_SAMPLES`].
    ///
    /// Pixels take no more until it's captured, so the same view gives the same image each time,
    /// unless they had taken more before ([`Captured::paths`]).
    ///
    /// The capture then waits as long as pixels keep taking paths, and fails with
    /// `api.path_traced` once they took none for 25 s, or once the connection that asked closes.
    /// Captures that show otherwise wait behind it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<NonZeroU32>,
    /// The most times a path bounces, from 0 to 64, in place of 16, for a `view_mode` of
    /// [`ViewMode::PathTraced`].
    ///
    /// At 0, points are lit only straight from lights, emitters and the sky, those behind smooth
    /// glass too. Each more adds the light that bounced once more. Refused with another
    /// `view_mode` or none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounces: Option<u32>,
}

/// What `capture` answers: the PNG's `path`, its size, and the pixel asked for.
///
/// - `path`: `None` if not written.
/// - The size: the PNG's, in pixels. That is the view's, or its [`Capture::rect`]'s, scaled to
///   [`Capture::most_side`].
/// - `pixel`: the bytes of the pixel asked for, if any.
/// - `ticks`: those the simulation had run in the frame it shows. While paused, that frame shows
///   the world as the last tick left it.
///
/// A capture waits up to 10 s for a frame in which every texture and mesh added before it is on
/// the GPU, rather than their stand-ins, and up to 25 s while a material's shader compiles. Then it
/// takes the next frame all the same, and `streaming` says so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Captured {
    /// `None` exactly when [`Capture::at`] was given without a `path`.
    #[serde(default)]
    pub path: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    /// The RGBA bytes of the pixel at [`Capture::at`], as the PNG has them, each read as
    /// [`ViewMode`] says.
    ///
    /// Alpha, which the PNG leaves out, is as the view drew it. `None` outside the view, and
    /// without `at`.
    #[serde(default)]
    pub pixel: Option<[u8; 4]>,
    pub ticks: u64,
    /// Whether textures or meshes were still decoding or streaming to the GPU in the frame it
    /// shows, or a material's shader compiling.
    ///
    /// That frame shows a stand-in for a texture or a shader, or nothing for a mesh.
    #[serde(default)]
    pub streaming: bool,
    /// How many paths each pixel had taken, where the view shows [`ViewMode::PathTraced`]: what
    /// was asked for, or more if they had taken more before, or if none were asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<u32>,
}

/// The most frames a `frames` captures.
pub const MOST_FRAMES: u32 = 1_000;

/// The most bytes of pixels a `frames` holds until its PNGs are written.
///
/// The bytes are `count` frames of its `rect`, or of the view as it is when asked, at four bytes a
/// pixel.
pub const MOST_FRAMES_BYTES: u64 = 1 << 30;

/// What `frames` takes: how many frames of the view to capture in a row, none skipped.
///
/// They're PNGs in `dir`, an absolute path to a directory that exists. They're named
/// `frame-0001.png`, `frame-0002.png` and on, over any files of those names there.
///
/// The first is the frame after one comes back with nothing on its way to the GPU, as `capture`
/// waits for, or after as long all the same. Each frame says whether it showed what was on its way.
/// They show the view as shown, with the viewport's settings, or what `view_mode` says in place of
/// its light. They come from frames not published to a view's memory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frames {
    pub dir: PathBuf,
    /// 1 to [`MOST_FRAMES`].
    pub count: u32,
    /// Each frame's viewpoint in turn, drawn like the viewport's is.
    ///
    /// The last is held for the frames after, as a scripted move and a hold. Frames while it waits
    /// for what's on its way are drawn from the first. Empty means the view's own: the viewport's
    /// or the game's. Each is checked, and its rotation normalized, like `viewport` does.
    #[serde(default)]
    pub viewpoints: Vec<Viewpoint>,
    /// The part of each frame to keep, `[x, y, width, height]` in pixels from the view's top left.
    ///
    /// It's cropped to the view as each frame comes back. Without it, the whole view.
    #[serde(default)]
    pub rect: Option<[u32; 4]>,
    /// As [`Capture::view_mode`].
    #[serde(default)]
    pub view_mode: Option<ViewMode>,
}

/// What `frames` answers: each frame captured, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Framed {
    pub frames: Vec<FrameShot>,
}

/// A frame `frames` captured.
///
/// It has its PNG and size, the ticks run in it, whether textures, meshes or shaders were still on
/// their way to the GPU ([`Captured::streaming`]), and its viewpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameShot {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub ticks: u64,
    pub streaming: bool,
    pub viewpoint: Viewpoint,
}

/// What `view` takes: the memory to publish the view into, as
/// [`view::Reader::name`](crate::view::Reader::name) names it, or `None` to stop.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    #[serde(default)]
    pub memory: Option<String>,
}

/// Where the view is seen from and how.
///
/// The view is seen from `position`, in `f64`s like the engine's positions, turned by `rotation`, a
/// unit quaternion, through `projection`. World space is right-handed with +Y up. A viewpoint
/// without rotation looks down -Z, with +X to its right and +Y up.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Viewpoint {
    pub position: [f64; 3],
    pub rotation: [f32; 4],
    pub projection: Projection,
}

impl Viewpoint {
    /// Whether each of its numbers is finite.
    pub fn is_finite(&self) -> bool {
        let projection = match self.projection {
            Projection::Orthographic { height, near, far } => [height, near, far],
            Projection::Perspective { fov, near } => [fov, near, 0.0],
        };
        self.position.iter().all(|number| number.is_finite())
            && (self.rotation.iter())
                .chain(&projection)
                .all(|number| number.is_finite())
    }
}

/// How a viewpoint projects onto the view, fitted to its aspect ratio.
///
/// Written `{"Orthographic":{"height":2.0,"near":-1.0,"far":1.0}}` or
/// `{"Perspective":{"fov":1.0472,"near":0.01}}`, as `entity` gives a camera's `projection`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Projection {
    /// Without perspective, as 2D games draw: the view spans `height` world units bottom to top,
    /// showing what's `near` to `far` in front. It projects if `height` is a positive normal
    /// number, and `near` and `far` are finite and differ.
    Orthographic { height: f32, near: f32, far: f32 },
    /// With perspective, as 3D games draw: the view spans `fov` radians bottom to top, showing
    /// what's at least `near` in front, however far. It projects if `fov` is more than 0 and less
    /// than π, and `near` is a positive normal number.
    Perspective { fov: f32, near: f32 },
}

/// An outline round what the view shows of some entities and every entity under each.
///
/// - `ids` are 16 hex digits. A model's nodes or a prefab's entities are among those under one.
/// - Where the entities touch, they make one shape, in one `color`: linear RGBA, alpha not
///   multiplied in.
/// - `width` is the solid band reaching out from their pixels, in view pixels. A width past 8
///   draws 8. A glow, at up to half the band's alpha, fades over as far again past the band.
///
/// No IDs, or IDs no entity has, outline nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outline {
    pub ids: Vec<String>,
    pub color: [f32; 4],
    pub width: f32,
}

/// A world axis plane, by its two axes: `"xy"`, 2D games' plane; `"xz"`, the ground; or `"yz"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plane {
    Xy,
    Xz,
    Yz,
}

/// What `viewport` takes: each part of the viewport left out to keep it, `null` to give it back to
/// the game, or its value.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewportSettings {
    /// In place of the game's own; its rotation is normalized.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub viewpoint: Option<Option<Viewpoint>>,
    /// In place of any the game's layers draw.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub outline: Option<Option<Outline>>,
    /// The plane of a grid fitted to the view, as the editor draws one.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub grid: Option<Option<Plane>>,
    /// Whether colliders' outlines show, in place of the game's choice.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub colliders: Option<Option<bool>>,
    /// What shows in place of the light ([`ViewMode`]).
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub view_mode: Option<Option<ViewMode>>,
    /// The passes left out ([`Pass`]), in any order. A pass named twice is left out once. An empty
    /// list, like `null`, gives the part back to the game.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub skip: Option<Option<Vec<Pass>>>,
    /// The most frames a second an embedded run renders, 1 or more, like a window's frame rate
    /// limit. The run renders no more than its client takes either way.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_fps: Option<Option<NonZeroU32>>,
    /// The share of the view's pixels rendered across and down, from 0.25 to 1, in place of the
    /// game's own.
    ///
    /// A game's graphics settings set it the same way. Any run takes it, headless ones too. A scale
    /// outside that range, or not a number, is refused.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub render_scale: Option<Option<f32>>,
}

/// A pass of the view the viewport can leave out, to find which makes what the view shows.
///
/// Each pass is named as the world `Environment`'s field that turns it on, or `shadows`, the
/// lights' field, or `lights`. The view draws as it would if the environment were without the pass, with every
/// frame as valid. The game, its environment and lights among it, is unchanged, and a capture of
/// the game's own view shows it as it is. A pass the view doesn't run leaves nothing out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pass {
    /// Ambient occlusion: the light from all around reaches every point whole.
    AmbientOcclusion,
    /// Bounce light: the sky lights every point whole, as without it.
    BounceLight,
    /// Reflections: what's opaque shows the sky's specular light in their place.
    Reflections,
    /// The lights' shadows: none casts any.
    Shadows,
    /// Height fog.
    Fog,
    /// Bloom.
    Bloom,
    /// Depth of field.
    DepthOfField,
    /// Motion blur.
    MotionBlur,
    /// Antialiasing, temporal or SMAA: each pixel shows what's at its center, drawn without an
    /// offset. Given back, temporal antialiasing starts afresh.
    Antialiasing,
    /// Color grading: the view's light as it's drawn.
    ColorGrading,
    /// The lens's vignette, chromatic aberration and grain.
    Lens,
    /// Auto exposure: the view is exposed at the environment's exposure.
    AutoExposure,
    /// The lights: none shines, and models show what else lights them, or black. An image sky's sun
    /// is the sky's.
    Lights,
    /// The sky: the clear color shows, and nothing lights the world from all around. Without lights
    /// either, unless they're left out too, models draw unlit.
    Sky,
}

impl Pass {
    /// Every pass, in the order of its variants.
    pub const ALL: [Self; 14] = [
        Self::AmbientOcclusion,
        Self::BounceLight,
        Self::Reflections,
        Self::Shadows,
        Self::Fog,
        Self::Bloom,
        Self::DepthOfField,
        Self::MotionBlur,
        Self::Antialiasing,
        Self::ColorGrading,
        Self::Lens,
        Self::AutoExposure,
        Self::Lights,
        Self::Sky,
    ];
}

/// What the view shows in place of its light, to see how it's made.
///
/// It's one of:
///
/// - a part of what lit shading takes or makes where models draw, by name, as `"roughness"`;
/// - an image the frame makes, by the debug name RenderDoc and ARCHITECTURE.md's Rendering give it,
///   as `{"image":"view depth"}`.
///
/// It shows as drawn, without antialiasing's offset or the metered exposure.
///
/// - A part of shading shows nothing after it: no antialiasing, fog, depth of field, motion blur,
///   bloom, color grading, lens or sky, and black behind what's drawn. An unlit material shows its
///   base color, and black for the rest, because it doesn't read the rest. So do sprites, circles
///   and text. Particles don't draw, because they aren't surfaces. Lines, grids and the canvas draw
///   as usual.
/// - An image takes the whole view on its own. It comes from a frame drawn like the game's except
///   for antialiasing, so every pass's images except antialiasing's are there, as `images` lists
///   them.
///
/// A capture PNG's pixel reads as each variant says. A value of 0 to 1 is its byte over 255, in
/// red, green and blue alike.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ViewMode {
    /// The base color (texture, vertices and factor), stored as a texture's sRGB colors; a
    /// specular-glossiness material's diffuse color.
    BaseColor,
    /// The normal in the world as shading turns it, normal map included.
    ///
    /// Each axis, from -1 to 1, is its byte over 255, times 2, less 1: X in red, Y in green and Z
    /// in blue.
    Normal,
    /// The normal before its normal map, read as [`ViewMode::Normal`].
    VertexNormal,
    /// 0 for a specular-glossiness material.
    Metallic,
    /// As shading takes it: from 0.045, the least it takes, to 1, widened where the normal turns
    /// across the pixel.
    Roughness,
    /// The share of ambient light that reaches it, as shading takes it: its material's occlusion
    /// map's and the view's ambient occlusion's.
    Occlusion,
    /// The light it gives off, its emissive, read as [`ViewMode::BaseColor`], past 1 shown as 1.
    Emissive,
    /// What it reflects head-on, as the frame's lights take it: a metallic-roughness material's
    /// 0.04 mixed with its base color by how metallic it is; a specular-glossiness material's
    /// specular color. Read as [`ViewMode::BaseColor`].
    SpecularColor,
    /// The light the frame's lights shade it with, the sun's among them, shadows and all, exposed
    /// and tonemapped as the view's light is.
    DirectLight,
    /// The light from all around, diffused and reflected, darkened by occlusion: the sky's, and
    /// bounce light's probes' where the view takes them.
    ///
    /// This and the next three read as [`ViewMode::DirectLight`].
    SkyLight,
    /// The view's reflection. It takes the place of as much of the sky's specular light.
    Reflection,
    /// The light it diffuses, the frame's lights' and the sky's.
    ///
    /// With [`ViewMode::SpecularLight`], it's all the light the view shows of it except its
    /// emissive.
    DiffuseLight,
    /// The light it reflects: the frame's lights' highlights, the sky's specular light and the
    /// view's reflection.
    SpecularLight,
    /// Indirect diffuse and specular light from bounce light's probes, darkened by occlusion and
    /// excluding direct sky light; black where the view takes no bounce light.
    ///
    /// Read as [`ViewMode::DirectLight`].
    BounceLight,
    /// The view's reflection as its ray found it, before the blur by roughness.
    ///
    /// It's the light found times how far it's trusted, black where it found nothing. It covers
    /// every opaque surface, at any roughness. Read as [`ViewMode::DirectLight`].
    TracedReflection,
    /// Why each opaque surface's reflection ray found what it did, or nothing, by color:
    ///
    /// - Red: how far behind what's there it passed. Green: how far it's trusted, so a trusted hit
    ///   is green.
    /// - Orange: found where the frame before didn't show, whose light it reads.
    /// - Magenta: found from behind a surface no back face bounds.
    /// - Gray: found nothing opaque.
    /// - Yellow: found its own surface, within 2 pixels.
    /// - Cyan: turned back toward the view.
    /// - Navy: passed its reach. Blue: left the view. White: took its last step.
    /// - Black: nothing opaque, or the view has no reflections.
    ReflectionRays,
    /// The view's light as paths traced through its models find it, accumulating frame by frame.
    ///
    /// It's light as it travels, as Cycles renders it, read as [`ViewMode::DirectLight`]: emitters
    /// light what they face, and nothing is clamped. It leaves out an atmosphere's haze and games'
    /// own shaders. The view keeps growing less noisy frame by frame until something it reads
    /// changes. A capture waits until every pixel has taken at least [`PATH_SAMPLES`] paths, at
    /// most 25 s. After that, it fails with `api.path_traced`, saying how many each took.
    /// [`Capture::paths`] asks for more or fewer, however long they take. A GPU without hardware
    /// for rays, as Macs' before the M3 are, traces the same light several times slower.
    PathTraced,
    /// An image the frame makes, by debug name, read by its kind:
    ///
    /// - colors: as they are, high dynamic range tonemapped like the view's light is;
    /// - depth: as `1 + log2(depth) / 24`, white at the near plane and a 24th darker each time the
    ///   distance doubles, black where nothing drew;
    /// - IDs and a visibility buffer: a color per value, black for 0;
    /// - motion, in world units, and normals: read as [`ViewMode::Normal`], -1 to 1;
    /// - one float a pixel: as its value.
    ///
    /// An image the frame doesn't make shows black, warning `renderer.no_image`.
    Image(String),
}

/// The most bytes a [`ViewMode::Image`]'s name has.
pub const MOST_IMAGE_NAME: usize = 64;

/// The minimum paths a pixel takes before a capture of [`ViewMode::PathTraced`] completes, unless
/// it asks for others ([`Capture::paths`]).
pub const PATH_SAMPLES: u32 = 1_024;

/// The most [`Capture::bounces`] takes.
pub const MOST_BOUNCES: u32 = 64;

/// What `viewport` answers: the viewport once set, each part `None` where it's the game's own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewportState {
    pub viewpoint: Option<Viewpoint>,
    pub outline: Option<Outline>,
    pub grid: Option<Plane>,
    pub colliders: Option<bool>,
    /// `None` from an engine older than view modes.
    #[serde(default)]
    pub view_mode: Option<ViewMode>,
    /// The passes left out, in [`Pass::ALL`]'s order, each once, never empty. `None` from an engine
    /// older than passes left out.
    #[serde(default)]
    pub skip: Option<Vec<Pass>>,
    /// `None` from an engine older than the cap, too.
    #[serde(default)]
    pub max_fps: Option<NonZeroU32>,
    /// `None` from an engine older than the render scale, too.
    #[serde(default)]
    pub render_scale: Option<f32>,
    pub by: By,
    /// How many times the viewport has changed in the run.
    ///
    /// A shared frame gives it as the revision it drew with
    /// ([`view::Frame::viewport_revision`](crate::view::Frame::viewport_revision)). A `viewport`
    /// that changes no part's value or setter doesn't count.
    pub revision: u64,
    /// The run's number, as `logs` gives it.
    ///
    /// By it, a client tells a restarted game, whose viewport starts afresh, from an unchanged
    /// viewport.
    pub run: u64,
    /// The viewpoint the last frame handed to the renderer drew from, the viewport's or the game's.
    ///
    /// `None` before the first frame, and while the viewpoint has a number that isn't finite, which
    /// JSON can't carry. A `viewport` setting a viewpoint answers before a frame draws with it.
    pub seen: Option<Viewpoint>,
}

/// Who set each part of the viewport, by the name it said hello with; `None` where it's the game's
/// own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct By {
    pub viewpoint: Option<String>,
    pub outline: Option<String>,
    pub grid: Option<String>,
    pub colliders: Option<String>,
    #[serde(default)]
    pub view_mode: Option<String>,
    #[serde(default)]
    pub skip: Option<String>,
    #[serde(default)]
    pub max_fps: Option<String>,
    #[serde(default)]
    pub render_scale: Option<String>,
}

/// What `overlays` takes: the debug overlays a development build's game shows over its view.
///
/// Overlays are named as [`Overlaid`] lists them, in any case, with `_` and `-` matching a space.
/// `only` turns every overlay off first. Then `on` turns its own on, and `off` its own off. A name
/// in both is refused. A part left out keeps what it was. A name no overlay has yet waits for a
/// game's overlay of that name ([`Overlaid::waiting`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlays {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    #[serde(default, skip_serializing_if = "crate::wire::is_false")]
    pub only: bool,
    /// The part of shading the view shows in place of its light, as the overlays' Render menu
    /// picks it; `null` for the light.
    ///
    /// It takes only parts of shading. The viewport's `view_mode` takes images and path tracing,
    /// and wins over this.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub view_mode: Option<Option<ViewMode>>,
    /// The passes the view leaves out, in place of those before. The viewport's `skip` adds its
    /// own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<Vec<Pass>>,
    /// Whether the overlays' bar shows, as the key below Esc opens and closes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar: Option<bool>,
}

/// What `overlays` answers: each overlay and whether it's on, then the Render menu's choices.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Overlaid {
    /// The engine's overlays, in the bar's order, while the game has them (`App::debug_overlays`).
    /// Then the game's, in the order it first asked for each.
    pub overlays: Vec<Overlay>,
    /// Names turned on that no overlay has yet, as given.
    pub waiting: Vec<String>,
    pub view_mode: Option<ViewMode>,
    /// In [`Pass::ALL`]'s order, each once.
    pub skip: Vec<Pass>,
    pub bar: bool,
}

/// A debug overlay, as [`Overlaid`] lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overlay {
    pub name: String,
    pub group: OverlayGroup,
    pub on: bool,
    /// For an engine's World overlay that's on, the lines and labels it drew in the last frame.
    ///
    /// 0 says it found nothing to show, such as velocities with nothing that moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drew: Option<u32>,
}

/// The menu of the overlays' bar an [`Overlay`] is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayGroup {
    /// Numbers in a corner of the view: frame times, memory, the simulation, input, the network,
    /// the log.
    Stats,
    /// The Performance, Entities and Inspector panels.
    Inspect,
    /// Lines and labels in the world, which captures show: colliders, velocities, bounds and the
    /// like.
    World,
    /// A game's own, named as it asks for it.
    Game,
}

/// What `pick` takes: the view's pixel `at`, `[x, y]` from its top left, as `input`'s cursor and a
/// capture's PNG have it.
///
/// `within` is an entity's ID or name, as in an editor's pick. Where it's the root of the model
/// drawn at the pixel, or one of its nodes, the answer is the node drawn there rather than the
/// root. A `within` ID of no living entity is treated as none; a name fails with `ecs.no_entity`
/// or `ecs.ambiguous_name` ([Entities](crate#entities)).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub at: [f64; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<String>,
}

/// What `pick` answers: the entity the view shows at the pixel, and its parent.
///
/// The entity comes by ID, with its name as [`Listed`](crate::Listed) has it when answered. Its
/// parent's ID and name follow, as a unit's for its shape.
///
/// - For a model's node, the entity is the model's root, because tools change the root in its
///   place. That holds unless [`Pick::within`] names that root or one of its nodes.
/// - All are `None` outside the view or where no entity draws.
/// - Only the name is `None` for an entity gone by the answer, whose ID is kept. It's also `None`
///   for a connection without `read` of `Name`, which `view` alone doesn't give.
/// - The parent's are `None` for a root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picked {
    pub id: Option<String>,
    pub name: Option<String>,
    /// Absent from an engine older than parents in picks.
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub parent_name: Option<String>,
}

/// What `cast` takes: a line of the world, or the view's pixel `at` to cast through, as
/// [`Pick::at`], else the view's middle, where a crosshair is.
///
/// - `from` and `to`, both `[x, y]` in the world, cast a line through what's solid in 2D: whether a
///   wall is between two characters, or what a shot hits. It reads the world, so it needs `read`,
///   but no camera. It takes no `at`. In a world whose bodies are all 3D it's `api.bad_params`.
/// - Without them, the ray goes from the camera, through 3D colliders and to z = 0 for 2D ones.
///
/// `exclude` is an entity's ID or name, whose colliders the ray passes through, such as the
/// player's for a camera behind it. A shot in a game skips its shooter the same way. Without it, a
/// camera's ray passes through the colliders the camera is inside, such as a first-person player's,
/// and a line hits the one it starts in.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cast {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<String>,
}

/// What `cast` answers: the entity whose collider the ray hits first, as [`Picked`] names it.
///
/// Both are `None` where it hits nothing, and the rest are absent then.
///
/// - `point`: where it hits in the world.
/// - `normal`: the unit vector out of the surface there.
/// - `distance`: how far from the view's camera, or from the line's start, in units.
///
/// A ray starting inside a collider hits it at 0, with a zero normal.
///
/// A camera's ray hits a 2D collider where it meets the plane z = 0, which 2D physics lies in, if
/// the collider holds that point. Its normal is along Z, toward the camera. A line in 2D hits its
/// side, at z 0. Of several colliders hit as far, the hit is the one of the lowest ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<f32>,
}

/// What `world_to_screen` takes: an `entity`, by ID or name, or a world `point`, `[x, y, z]`; one
/// of them.
///
/// An entity's point is the middle of its `bounds`, as `entity` answers them, else its origin.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldToScreen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<[f64; 3]>,
}

/// What `world_to_screen` answers: where the view shows a point, from the viewpoint the last frame
/// drew.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenPoint {
    /// The world point projected.
    pub point: [f64; 3],
    /// The view's pixel there, `[x, y]` from its top left, as [`Pick::at`].
    ///
    /// `None` outside the view, behind the camera, or nearer than its near plane. It's given
    /// whether the point is hidden or not: a `pick` there says what shows.
    pub at: Option<[f64; 2]>,
    /// How far the view's camera turns to face the point, in radians right and up of the view's
    /// middle, about its own axes.
    ///
    /// `None` without perspective. A game turning its camera by mouse motion turns it by the motion
    /// times its sensitivity.
    pub turn: Option<[f64; 2]>,
    /// How far it is from the view's camera, in units.
    pub distance: f64,
}

/// What `images` answers: the images [`ViewMode::Image`] names that the reading frame made, in its
/// order, each name once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageList {
    pub images: Vec<FrameImage>,
}

/// An image a frame makes, as `images` lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameImage {
    /// Its debug name, which [`ViewMode::Image`] takes, as RenderDoc and ARCHITECTURE.md's
    /// Rendering name it: `"view depth"`, `"bloom 1"`.
    pub name: String,
    /// What it holds, which says how a view mode reads it.
    pub kind: ImageKind,
    /// Its `[width, height]` in pixels, which a view mode stretches over the view.
    pub size: [u32; 2],
}

/// What an image a frame makes holds, as [`ViewMode::Image`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageKind {
    Color,
    Hdr,
    Ids,
    Motion,
    Visibility,
    Depth,
    Scalar,
    Normals,
}
