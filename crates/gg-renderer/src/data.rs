//! The plain data a renderer is given each frame and at its start, and what it reports back.

use std::mem;
use std::num::NonZeroU64;
use std::path::Path;
use std::time::Duration;

use gg_core::math::DVec3;

use crate::{
    AmbientOcclusion, Antialiasing, Atmosphere, AutoExposure, BounceLight, ColorGrading,
    DepthOfField, DisplayOutput, Draws, Fog, GpuChoice, ImagePlacement, KeptSprite, KeptSprites,
    Lens, Materials, Meshes, MotionBlur, Outline, PixelPick, Reflections, RenderLight, Scene,
    Shaders, ShadowQuality, SkyImage, Textures, Tonemapper, UploadPath, ViewMode, Viewpoint, mesh,
    model, shader, texture,
};
#[cfg(doc)]
use crate::{MAX_PICKS, MIN_RENDER_SCALE, Renderer};

/// The `size` pixels of a frame whose top left is at `origin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub origin: [u32; 2],
    pub size: [u32; 2],
}

impl Viewport {
    /// Width over height: the aspect ratio the game's view is projected with.
    pub fn aspect(&self) -> f32 {
        let [width, height] = self.size;
        width as f32 / height as f32
    }

    /// The part of it inside `other`, if any.
    pub(crate) fn within(self, other: Self) -> Option<Self> {
        let side = |axis: usize| {
            let start = self.origin[axis].max(other.origin[axis]);
            let end =
                (self.origin[axis] + self.size[axis]).min(other.origin[axis] + other.size[axis]);
            (end > start).then_some((start, end - start))
        };
        let ((x, width), (y, height)) = (side(0)?, side(1)?);
        Some(Self {
            origin: [x, y],
            size: [width, height],
        })
    }
}

/// What a frame drew in the game's view, reported by [`Renderer::drawn`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawCounts {
    /// Instanced draws: one per run of consecutive draws of one mesh and shader with the same
    /// faces.
    ///
    /// A mesh with levels of detail counts one per level its run drew at. If it blends or is on
    /// the canvas, it counts one per stretch in a row at a level instead. Each emitter adds one.
    pub draws: usize,
    /// Meshes drawn: one per draw pushed to [`Draws`] that culling kept. Each slot of an emitter's
    /// ring counts one too, with a particle or not.
    pub instances: usize,
    /// Their triangles at the levels drawn, culled ones included: the GPU's work.
    pub triangles: usize,
}

impl std::ops::AddAssign for DrawCounts {
    fn add_assign(&mut self, other: Self) {
        self.draws += other.draws;
        self.instances += other.instances;
        self.triangles += other.triangles;
    }
}

/// What's been added to, replaced in or removed from the registries since last taken, and what's
/// changed in a [`Scene`].
///
/// The registries are [`Meshes`], [`Shaders`], [`Textures`] and [`Materials`], in order. Before it
/// draws, a frame makes the shaders' pipelines, queues the meshes and textures to stream, writes
/// the materials and the scene into their tables, and applies the removals.
///
/// Taking moves the changes out of the registries. The registries go on handing out handles, so a
/// renderer on another thread renders what they handed out before. `Uploads` keeps its memory, so
/// a frame that adds nothing allocates nothing.
#[derive(Default)]
pub struct Uploads {
    pub(crate) meshes: Vec<mesh::Change>,
    pub(crate) shaders: Vec<shader::Change>,
    pub(crate) textures: Vec<texture::Change>,
    /// Writes into written textures, after the changes, and their pixels.
    pub(crate) writes: Vec<texture::Write>,
    pub(crate) write_bytes: Vec<u8>,
    pub(crate) materials: Vec<model::Change>,
    pub(crate) scene: Vec<mesh::SceneChange>,
    pub(crate) kept_sprites: Vec<(u32, KeptSprite)>,
}

impl Uploads {
    /// Takes what's changed in `meshes`, `shaders`, `textures` and `materials` since last taken,
    /// after what it holds.
    pub fn take(
        &mut self,
        meshes: &mut Meshes,
        shaders: &mut Shaders,
        textures: &mut Textures,
        materials: &mut Materials,
    ) {
        self.meshes.append(&mut meshes.changes);
        self.shaders.append(&mut shaders.changes);
        self.textures.append(&mut textures.changes);
        self.materials.append(&mut materials.changes);
        self.take_writes(textures);
    }

    /// Takes `textures`' writes after those it holds.
    ///
    /// A write of the region a held write writes, in the same texture, takes the held write's
    /// place. So frames that don't render, as while a window is minimized, hold at most a
    /// texture's worth of writes for each region written.
    fn take_writes(&mut self, textures: &mut Textures) {
        if self.writes.is_empty() {
            self.write_bytes.clear();
            mem::swap(&mut self.writes, &mut textures.writes);
            mem::swap(&mut self.write_bytes, &mut textures.write_bytes);
            return;
        }
        for write in textures.writes.drain(..) {
            let pixels = &textures.write_bytes[write.start..][..write.bytes()];
            let held = self.writes.iter().find(|held| {
                (held.index, held.origin, held.size) == (write.index, write.origin, write.size)
            });
            match held {
                Some(held) => {
                    self.write_bytes[held.start..][..held.bytes()].copy_from_slice(pixels)
                }
                None => {
                    let start = self.write_bytes.len();
                    self.write_bytes.extend_from_slice(pixels);
                    self.writes.push(texture::Write { start, ..write });
                }
            }
        }
        textures.write_bytes.clear();
    }

    /// Whether it changes nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.meshes.is_empty()
            && self.shaders.is_empty()
            && self.textures.is_empty()
            && self.writes.is_empty()
            && self.materials.is_empty()
            && self.scene.is_empty()
            && self.kept_sprites.is_empty()
    }

    /// Whether it may change any of what casts a shadow, other than by the scene's changes: a mesh,
    /// a shader or a texture comes, changes or goes. Textures of data, like pages of glyphs, are
    /// read by no caster. A material that changes, or a texture's pixels, change only the casters
    /// they cut out, which [`MeshPass::casters_read`](mesh::MeshPass::casters_read) notes.
    pub(crate) fn changes_casters(&self) -> bool {
        !(self.meshes.is_empty()
            && self.shaders.is_empty()
            && self.textures.iter().all(texture::Change::of_data))
    }

    /// Whether it adds or changes meshes or textures. A frame writes their uploads before drawing.
    pub fn uploads_assets(&self) -> bool {
        !self.meshes.is_empty() || !self.textures.is_empty()
    }

    /// Takes what's changed in `scene` since last taken, after what it holds.
    ///
    /// A frame writes the changes to the GPU before drawing the scene. So a frame that doesn't
    /// render leaves them for the next.
    pub fn take_scene(&mut self, scene: &mut Scene) {
        self.scene.append(&mut scene.changes);
    }

    /// Takes the slots set in `kept` since last taken, with their records.
    ///
    /// A frame writes them to the GPU before drawing. A frame that doesn't render leaves them for
    /// the next, a record a slot.
    pub fn take_kept_sprites(&mut self, kept: &mut KeptSprites) {
        kept.take(&mut self.kept_sprites);
    }

    /// How many kept sprites' records it holds, for tests.
    #[doc(hidden)]
    pub fn kept_sprites_set(&self) -> usize {
        self.kept_sprites.len()
    }
}

/// The default [`Settings::upload_budget`]: 16 MiB. That's about a millisecond over PCIe, and one
/// staging allocation.
pub const DEFAULT_UPLOAD_BUDGET: u64 = 16 << 20;

/// The [`Settings::stand_in_after`] of a game: about a frame at 60 a second.
///
/// A pipeline made ahead comes from the pipeline cache in microseconds, and one that the driver
/// compiles takes longer than this.
pub const DEFAULT_STAND_IN_AFTER: Duration = Duration::from_millis(16);

/// What's streaming to the GPU, reported by [`Renderer::streaming`].
///
/// `assets` counts the meshes and textures queued, being copied, or copied but not yet drawable.
/// `bytes` is what's left to copy. `pipelines` counts those being made while other shaders stand
/// in for theirs ([`Settings::stand_in_after`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Streaming {
    pub assets: usize,
    pub bytes: u64,
    pub pipelines: usize,
}

impl Streaming {
    /// Whether every mesh and texture added is drawable or removed, and everything draws by its
    /// own shader.
    pub fn is_empty(&self) -> bool {
        self.assets == 0 && self.pipelines == 0
    }
}

/// What a frame draws besides UI: plain data the engine extracts each frame.
///
/// The view's passes run in this order, so a game's UI on the canvas shows none of those before it:
///
/// 1. `draws`: what's opaque, its fog, then what blends.
/// 2. Antialiasing.
/// 3. Reflections keep the colors, and the exposure is metered.
/// 4. Depth of field, then motion blur.
/// 5. Bloom and color grading.
/// 6. The lens, then the view's blur.
/// 7. Upscaling, if `render_scale` is below 1.
/// 8. The tonemapper, then `canvas` over what it shows, then `display`'s settings, then the
///    outline.
pub struct RenderData<'a> {
    /// What the view clears to, tonemapped with what it draws, and the frame around it, as it is.
    /// Linear RGBA.
    pub clear_color: [f32; 4],
    /// How the view's HDR colors map into 0 to 1.
    ///
    /// [`Tonemapper::None`] clamps, showing that range as drawn. The others dither against banding
    /// in the output's bits. Under `None`, only what the canvas covers and a blurred view are
    /// dithered, and colors of 8 bits on an opaque canvas stay exact.
    pub tonemapper: Tonemapper,
    /// How the view and its canvas show on the player's display: in SDR or HDR, and as the player
    /// set them to see by.
    ///
    /// The view read back shows the player's settings too, but always in SDR. The UI and the frame
    /// round the view show without them.
    pub display: DisplayOutput,
    /// How the view is antialiased.
    ///
    /// [`Antialiasing::Taa`] resolves each frame against the frames before if the last drew and
    /// resolved the view at its sizes. Otherwise it resolves from only this frame. [`Antialiasing::Smaa`] works
    /// on each frame by itself. [`Antialiasing::None`] draws each pixel's center.
    pub antialiasing: Antialiasing,
    /// The view's pixels rendered per pixel it shows, across and down.
    ///
    /// 1 renders each pixel. Below 1 renders fewer, down to [`MIN_RENDER_SCALE`]. Out of range
    /// clamps, and a non-finite scale is 1.
    ///
    /// - The view's draws render at the scaled size.
    /// - [`Antialiasing::Taa`] resolves them at the view's size, so the passes after it run there.
    ///   Its history starts afresh as the scale changes, but not as `frame_time` draws fewer.
    /// - Otherwise the passes after the draws run at the scaled size, then the colors are upscaled
    ///   to the view's.
    /// - The canvas, the outline, picks and the view read back keep the view's own pixels.
    pub render_scale: f32,
    /// The time that the view's frames keep to under [`Antialiasing::Taa`], by drawing it smaller than
    /// `render_scale` while the GPU takes longer. `None` draws it at `render_scale` whatever it takes.
    ///
    /// - The scale falls to two thirds of `render_scale` at the least, and no lower than 0.5. A frame
    ///   that takes too long there takes as long as it takes.
    /// - It follows the GPU's times of the frames before ([`Renderer::gpu_time`](crate::Renderer::gpu_time)),
    ///   so the same view may be drawn at another scale on another run.
    /// - What the view keeps over frames, such as its antialiasing's history, outlives a change.
    pub frame_time: Option<Duration>,
    /// What lit shading multiplies light by, unless `auto_exposure` adapts it.
    ///
    /// Light in physical units, such as lux and candela, times this is what the tonemapper maps.
    /// Unlit draws (sprites, text, unlit materials) keep their colors. Shaders read it from the
    /// frame's data ([`Shaders::add`]).
    pub exposure: f32,
    /// The luminance an emission of 1 gives off, in cd/m²: materials'
    /// ([`Material::emissive`](crate::Material::emissive)) and draws'
    /// ([`MeshDraw::emitting`](crate::MeshDraw::emitting)).
    ///
    /// Emission is light, so it's exposed as the lights' is. `None` is what shows as 1 at
    /// `exposure`, 1 over it: white, until the exposure adapts away from there. Set it to change
    /// `exposure` without changing how much of the light is emitters'. 1 takes emission in cd/m².
    pub emission_luminance: Option<f32>,
    /// How the exposure adapts to what the view sees: see [`AutoExposure`]. `None` exposes every
    /// frame at `exposure`.
    ///
    /// - Each frame that renders the view meters it. The frame two later reads that metering back
    ///   as it begins, so no frame waits. It shades at the last frame's exposure, moved toward the
    ///   last metering by how far `time` moved.
    /// - Until a metering comes back, frames shade at `exposure`, within the bounds. Then they take
    ///   each metering's exposure at once, until the light has settled ([`AutoExposure`]).
    /// - A change to the bounds, the compensation or the speeds applies in its frame. A change to
    ///   the percentiles drops earlier meterings until one made with them comes back. That
    ///   metering is taken at once.
    /// - Every reader takes the adapted exposure, including shaders through the frame's data.
    ///   Antialiasing's history and the colors reflections trace against are scaled by its change.
    pub auto_exposure: Option<AutoExposure>,
    /// Whether the view is seen from the tool API viewport's viewpoint rather than the game's
    /// camera.
    ///
    /// Exposure adapts separately for each. So a tool looking round a dark room doesn't expose the
    /// game's view, or a capture of it, for the room. A frame of the game's view while a tool
    /// looks, such as a capture, takes the game's exposure as last adapted, moved toward its last
    /// metering.
    pub from_viewport: bool,
    /// The view's time in seconds, which shaders read ([`Shaders::add`]).
    pub time: f32,
    /// The view's lights, which shaders read ([`Shaders::add`]).
    ///
    /// Without lights or a sky, models' materials draw unlit, only by base color. The brightest
    /// directional light with a shadow distance casts shadows
    /// ([`RenderLight::shadow_distance`]). Under an image sky with a sun, the sky's sun lights in
    /// place of the directional lights: see [`SkyImage`].
    pub lights: &'a [RenderLight],
    /// What the view shows behind the world, in place of the clear color, and is lit by from all
    /// around. Shaders read it too.
    ///
    /// It applies from the first frame that renders the view once its texture's slot shows its own
    /// image, and that frame prefilters the image. It applies again at each new image. While the
    /// slot shows a stand-in, there's no sky and no sky light. A shining directional light stands
    /// for the sky's sun, and the sky's light then leaves the sun out ([`SkyImage`]).
    pub sky: Option<SkyImage>,
    /// How much the view blooms, from 0 (none) to 1.
    ///
    /// The view is lerped toward a weighted mean of ever blurrier copies. That spreads light round
    /// what's bright without adding any. A view under 32 pixels on a side doesn't bloom.
    pub bloom: f32,
    /// How the view's light is graded ([`ColorGrading`]). The identity costs nothing.
    pub color_grading: ColorGrading,
    /// How ambient occlusion darkens the light from all around ([`AmbientOcclusion`]).
    ///
    /// It's computed only in a frame where a sky or bounce light lights the view through a
    /// perspective, and something opaque draws.
    pub ambient_occlusion: Option<AmbientOcclusion>,
    /// Light bounced off the view's models into shade, and sky light kept off what they cover.
    ///
    /// Only a perspective frame takes [`BounceLight`], where the renderer keeps what it traces
    /// ([`Settings::bounce_light`]); else it takes none, and a renderer that doesn't keep it
    /// warns `renderer.no_bounce_light` once.
    pub bounce_light: Option<BounceLight>,
    /// The view's height fog ([`Fog`]).
    ///
    /// A pass fogs what's opaque, the sky or clear color included, from the view's depth. What
    /// blends fogs itself as it draws: models, particles, sprites, circles and text. Lines and
    /// grids don't, because they're for seeing by, and neither does the canvas. `None`, or fog of
    /// no density, fogs nothing.
    pub fog: Option<Fog>,
    /// How the view reflects what it shows ([`Reflections`]), in place of the sky's specular light
    /// on what's opaque.
    ///
    /// Reflections are traced through the view's depth against the colors the frame before kept,
    /// antialiased. Only a frame that something lights through a perspective keeps colors: a sky,
    /// bounce light or `lights`.
    /// Such a frame also traces if the frame before kept colors at its size and something opaque
    /// draws.
    pub reflections: Option<Reflections>,
    /// The atmosphere, shown behind the world in place of `sky`.
    ///
    /// It lights the view like an image sky would, under its sun: the brightest shining
    /// directional light, the first of equals.
    ///
    /// - Its tables are made each frame that renders the view. Its light is prefiltered again as
    ///   the sun turns: past a hundredth of a degree at the horizon, up to 1° high in the sky.
    ///   It's also prefiltered again as the viewer rises or falls 100 m, but not as the sun
    ///   brightens.
    /// - The sun's illuminance is taken outside the atmosphere. Lit shading gets it dimmed by the
    ///   transmittance from the viewer toward the sun. Once the sun has set, lit shading gets none,
    ///   and the sun casts no shadows either.
    /// - What it lights is hazed by its distance from the viewer, in world units, meters. So are
    ///   particles, lit or not.
    pub atmosphere: Option<Atmosphere>,
    /// The view's depth of field ([`DepthOfField`]): blurred by circles of confusion from its
    /// depth, or from its rows for a tilt-shift. A lens's only under a perspective, because
    /// without one there's no lens.
    pub depth_of_field: Option<DepthOfField>,
    /// The view's motion blur ([`MotionBlur`]): blurred by how far what it shows moved since the
    /// frame before.
    pub motion_blur: Option<MotionBlur>,
    /// How finely the light that casts shadows casts them ([`ShadowQuality`]).
    pub shadow_quality: ShadowQuality,
    /// What a camera's lens and film do to the view ([`Lens`]). [`Lens::NONE`] costs nothing.
    pub lens: Lens,
    /// How far the whole view is out of focus under its canvas, as behind a menu: 0 for none to 1.
    ///
    /// It widens evenly, as a soft defocus of one width rather than a glow round a sharp view. At 1
    /// its standard deviation is a 40th of the view's shorter side. Out of range clamps, and NaN is
    /// none. 0 costs nothing.
    ///
    /// A blurred view is kept once nothing it's drawn from has changed for 128 frames, as behind a
    /// menu that holds the world. Later frames show it as it was, and draw only the canvas. They
    /// draw it again from the first frame that changes something, picks, outlines, or shows a lit
    /// sprite on the canvas.
    pub view_blur: f32,
    /// Where the game's view shows in the frame.
    ///
    /// The meshes draw into the view's own image, at its size. The frame shows that image there
    /// under the UI, or where the main window's UI paints a `ViewCallback`.
    pub viewport: Viewport,
    /// What the view sees the world from.
    pub viewpoint: Viewpoint,
    /// What every position the frame draws is relative to, in `f32`, the viewpoint's included
    /// ([`Viewpoint::relative_to`]).
    ///
    /// An origin near the viewpoint keeps what's near the viewpoint as precise far from the
    /// world's origin as at it. Fog's height and the atmosphere's altitude are absolute.
    pub origin: DVec3,
    /// Whether the view cut to `viewpoint` since the frame before, rather than moved there.
    ///
    /// A viewpoint set through the tool API's viewport, a camera switch, or a game's
    /// `Context::cut_camera` cuts. A cut frame keeps nothing of the view before it:
    ///
    /// - TAA resolves without its history, so the frame shows only what it draws.
    /// - Ambient occlusion doesn't average with the frame before's.
    /// - The fog's volume doesn't blend into the frame before's light.
    /// - Motion blur treats the camera as still.
    /// - An exposure that adapts takes what it meters of the new view at once.
    /// - Bounce light's probes are the world's rather than the view's, so those near the new viewpoint go
    ///   on. All start over, and take some 45 to 60 frames to settle, where the view leaves them
    ///   behind, or where another scene, sky or other lights come with the cut. A scene that was there
    ///   before has its light as it was left, unless a mesh went since.
    ///
    /// A frame [`from_viewport`](Self::from_viewport) keeps the first three histories, because a
    /// tool's look cuts with every move, and they follow a move.
    pub cut: bool,
    /// Whether the view jumped to `viewpoint` within its place since the frame before, as a
    /// teleport takes it, rather than moved there.
    ///
    /// The frame keeps nothing of the view before, as after a [`cut`](Self::cut). But the view is taken
    /// to look at things about as far off as before, so bounce light's probes move along with it.
    pub jumped: bool,
    /// The meshes, shaders and textures added, replaced or removed since a frame last took them.
    /// The frame takes them first.
    pub uploads: &'a mut Uploads,
    /// What to draw.
    pub draws: &'a Draws,
    /// What draws after `draws` in the view's own space, like a game's UI.
    ///
    /// Each transform takes a draw's space to the view's pixels, from its bottom left, +Y up, at
    /// its near plane. So each draw shows over everything before it. It isn't tonemapped: its
    /// colors show as given, clamped to 0 to 1, under any `tonemapper`. Sprites, circles, glyphs
    /// and panels draw here. Other draws don't show.
    pub canvas: &'a Draws,
    /// At most [`MAX_PICKS`], read and answered as [`PixelPick`] says.
    pub picks: &'a [PixelPick],
    /// Whether the frame reads picks.
    ///
    /// A frame that doesn't, such as one rendering another view than the picks were asked of,
    /// leaves `picks` and those waiting for the next frame that does. It still answers those the
    /// frame two before read.
    pub read_picks: bool,
    /// What the frame outlines in the view after reading the picks, if anything. It's drawn into
    /// the view's image, so the view read back shows it.
    pub outline: Option<Outline<'a>>,
    /// Whether the frame reads the view back, outline and all, for [`Renderer::view_read`].
    pub read_view: bool,
    /// Whether the frame lists the images [`ViewMode::Image`] finds, for [`Renderer::images`].
    pub list_images: bool,
    /// What the view shows in place of its light, to see how it's made ([`ViewMode`]).
    ///
    /// It's drawn without antialiasing's jitter, and isn't metered: exposure goes on adapting as
    /// it did.
    ///
    /// - A part of shading skips the passes after the view's draws (fog, depth of field, motion
    ///   blur, bloom, color grading, lens and the view's blur). It also skips the sky, and is
    ///   cleared to black. It's tonemapped only where it's light. The canvas draws over it.
    /// - An image comes from a frame drawn like the game's except for antialiasing, so those
    ///   passes make their images. The canvas doesn't draw over it.
    /// - Either shows without `display`'s brightness and color vision, so its values stay.
    /// - The frames after antialias afresh, and reflect what the last frame showing the view's
    ///   light kept.
    pub view_mode: Option<ViewMode<'a>>,
    /// Pixels the view shows in place of `draws`, such as another process's game.
    ///
    /// They show where [`Pixels::at`] and [`Pixels::shown`] place them, as far as the view
    /// reaches. The rest is the clear color. The frame then draws nothing in the view and answers
    /// its picks 0. Pixels to show again that no frame wrote at their size show nothing.
    pub pixels: Option<Pixels<'a>>,
}

impl RenderData<'_> {
    /// The exposure an emission of 1 shows as 1 at: 1 over
    /// [`emission_luminance`](Self::emission_luminance), or [`exposure`](Self::exposure). More than
    /// 0, and infinite for an emission that gives nothing off.
    pub(crate) fn emission_exposure(&self) -> f32 {
        (self.emission_luminance.filter(|given| given.is_finite()))
            .map_or(self.exposure, |given| 1.0 / given.max(0.0))
            .max(f32::MIN_POSITIVE)
    }

    /// Whether the frame keeps none of the view's histories, as [`cut`](Self::cut) and
    /// [`jumped`](Self::jumped) say.
    pub(crate) fn forgets_history(&self) -> bool {
        (self.cut || self.jumped) && !self.from_viewport
    }

    /// Whether it cuts to another view, where bounce light's probes may start over too, as
    /// [`cut`](Self::cut) says.
    pub(crate) fn forgets_probes(&self) -> bool {
        self.cut && !self.from_viewport
    }
}

/// Pixels for [`RenderData::pixels`].
///
/// It holds their width and height, and tightly packed rows of sRGB-encoded RGBA8, top row first.
/// `None` bytes show those the last rendering frame wrote, if it wrote some of this size.
#[derive(Clone, Copy, Debug)]
pub struct Pixels<'a> {
    pub size: [u32; 2],
    pub bytes: Option<&'a [u8]>,
    /// Their top left from the view's, in pixels. Negative where they're cut off.
    pub at: [i32; 2],
    /// How large they show, in pixels: `size` shows them a pixel each. Neither side is 0.
    pub shown: [u32; 2],
}

impl Pixels<'_> {
    /// Where they show in the view.
    pub(crate) fn placed(&self) -> ImagePlacement {
        ImagePlacement {
            at: self.at,
            shown: self.shown,
            size: self.size,
        }
    }
}

/// How a renderer's rays find what they hit, for views that show [`ViewMode::PathTraced`].
///
/// Each way finds the same triangles, so a view shows the same light by any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tracing {
    /// It traces nothing, so such a view shows black, warning `renderer.no_tracing`.
    ///
    /// A shipped game's, because a renderer that traces holds memory before any view asks, as one
    /// that keeps what bounce light traces does ([`Settings::bounce_light`]):
    ///
    /// - A device with ray queries takes about 10 MiB more of the GPU's memory.
    /// - Without them, each model mesh's positions and level 0's indices stay on the CPU until it's
    ///   first traced.
    Off,
    /// By the GPU's hardware where it has any, and else as [`Walked`](Self::Walked).
    Best,
    /// By the GPU's hardware, to test it: ray queries, or on a Mac, Metal's rays
    /// (`gg_gpu::MetalRays`). A GPU without either keeps the renderer from starting
    /// (`gpu.no_ray_query`).
    Queried,
    /// Through hierarchies of boxes the renderer builds on the CPU and walks in its shader, to
    /// test them: the way of a GPU without hardware for rays, as Macs' before the M3 are.
    Walked,
}

impl Settings<'_> {
    /// Whether the device opens with ray queries, or `None` for as the GPU can.
    pub(crate) fn ray_query(&self) -> Option<bool> {
        match self.tracing {
            Tracing::Off if self.bounce_light => None,
            Tracing::Off | Tracing::Walked => Some(false),
            Tracing::Best => None,
            Tracing::Queried => Some(true),
        }
    }

    /// Whether the renderer keeps what rays trace through: for paths, for bounce light, or both.
    pub(crate) fn traces(&self) -> bool {
        self.tracing != Tracing::Off || self.bounce_light
    }
}

/// How to set up a renderer.
pub struct Settings<'a> {
    /// Which GPU to render on.
    pub gpu: GpuChoice<'a>,
    /// Present at the display's refresh rate, rather than as fast as frames are rendered. That
    /// tears where the driver has no way around it.
    pub vsync: bool,
    /// Upload meshes and textures this way rather than the GPU's best, to test or measure each. A
    /// way the GPU lacks keeps the renderer from starting (`gpu.no_upload_path`).
    pub uploads: Option<UploadPath>,
    /// Draw meshlets through mesh shaders or not, rather than as the GPU can, to test or measure
    /// each.
    ///
    /// `shaders/model.slang` says how. Mesh shaders the GPU lacks keep the renderer from starting
    /// (`gpu.no_mesh_shaders`).
    pub mesh_shaders: Option<bool>,
    /// How views that show [`ViewMode::PathTraced`] trace their paths.
    pub tracing: Tracing,
    /// Whether frames may take bounce light, which rays traced through the view's models bring.
    ///
    /// Off (`false`) by default so games without bounce light pay no ray-query or BVH source
    /// overhead. When enabled, the renderer keeps what rays trace through, as one that traces
    /// paths does ([`Tracing`]): the device opens with ray queries where the GPU has them, about
    /// 10 MiB more of its memory, and without them each model mesh keeps its positions
    /// and level 0's indices on the CPU until it's first traced. Under [`Tracing::Walked`] or
    /// [`Tracing::Queried`], rays find hits as it says.
    pub bounce_light: bool,
    /// Let rays skip masked triangles' alpha tests through opacity micromaps or not, rather than
    /// as the GPU can, to test or measure each: they change no image. Micromaps the GPU lacks, or
    /// asked for without ray queries ([`Tracing`]), keep the renderer from starting
    /// (`gpu.no_micromaps`).
    pub micromaps: Option<bool>,
    /// Shade models' opaque and masked materials drawn by meshlets from a visibility buffer, as
    /// `shaders/visibility.slang` says. Otherwise they shade like everything else draws, to test
    /// or measure each.
    pub visibility_buffer: bool,
    /// Under bounce light, gather what light reaches each point the view shows by rays of its own,
    /// in place of the probes' light and ambient occlusion on what's opaque.
    ///
    /// Contacts darken and near surfaces color each other as paths traced show. It isn't on by
    /// default, because it takes Bistro's frames 1.3 times as long (docs/PLAN.md).
    pub gathers_light: bool,
    /// Compute ambient occlusion at half the size the view is drawn at or at all of it, to test or
    /// measure each.
    ///
    /// Without it, the view's size decides: half past 1920 by 1080 pixels, upsampled by depth.
    pub half_size_occlusion: Option<bool>,
    /// About how many rays a frame's reflections may trace through the scene under TAA, to test or
    /// measure each.
    ///
    /// Past it, surfaces trace theirs less often, by their neighbors' and the frames before. Without
    /// it, the GPU decides: more where it has ray queries.
    pub reflection_rays: Option<u32>,
    /// The most bytes a frame copies to the GPU while streaming: [`DEFAULT_UPLOAD_BUDGET`] unless a
    /// test or measurement wants another.
    ///
    /// - A frame copies parts of the queue in order while under budget. It cuts the part that would
    ///   cross the budget, but never below the smallest whole part (a row of a texture's level, or
    ///   16 bytes of a buffer), so each frame progresses.
    /// - Through a transfer queue, a frame that begins with two or more earlier frames' copies
    ///   unfinished copies nothing. So what's in flight stays within three frames' budgets, however
    ///   far the frames outpace the copy engine.
    pub upload_budget: u64,
    /// Engine shaders whose pipelines are pre-built at startup, by [`Shaders::engine`]'s names.
    ///
    /// Empty builds no shader pipelines at startup. Every other shader builds each variant lazily
    /// on the first frame that draws with it. A name that isn't an engine shader's panics.
    pub shaders: &'a [&'a str],
    /// How long a frame waits for a material's model shader to compile, before one like it draws the
    /// material meanwhile: one with layers (a clearcoat, a sheen, light let through) as if it had
    /// none.
    ///
    /// For games, whose play a driver's compiler would stop for a second or two
    /// ([`DEFAULT_STAND_IN_AFTER`]). [`Renderer::streaming`] counts what's compiling. With `None`, a
    /// frame waits for as long as it takes and shows just what it was given, as baking and tests
    /// want.
    pub stand_in_after: Option<Duration>,
    /// Make every pipeline through a pipeline cache holding this.
    ///
    /// If [`Renderer::pipeline_cache`] gave it on the same GPU and driver, its pipelines are made
    /// in a fraction of the time. Other data starts the cache empty, as
    /// `Device::load_pipeline_cache` says. `None` makes pipelines without one.
    pub pipeline_cache: Option<&'a [u8]>,
    /// The file `pipeline_cache` was read from, which its warnings name.
    pub pipeline_cache_file: Option<&'a Path>,
    /// Capture this frame through RenderDoc, counting rendered frames from 1, and log the capture's
    /// path. RenderDoc's layer must be active, as under `renderdoccmd capture`, or the renderer
    /// doesn't start (`renderer.no_renderdoc`).
    pub capture: Option<NonZeroU64>,
    /// Time each stage of a frame on the GPU ([`Renderer::stage_times`]), and have the messages of
    /// a hang name the pass the GPU was in ([`Frames::mark_passes`](gg_gpu::Frames::mark_passes)).
    /// Development builds do. It takes about 1% of Bistro's GPU time on an M5 Max.
    pub watched: bool,
    /// The most frames skipped in a row for want of GPU memory, at least 16 ms each. The next one
    /// without room fails with `gpu.out_of_memory`. `None` skips them for as long as it lasts.
    ///
    /// It counts frames, not time, because a minimized window or a long load renders none. One
    /// skip before such a wait and one after it would look like a long run.
    pub most_skipped: Option<u32>,
}
