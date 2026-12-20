//! egui's meshes, drawn over the frame.

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use epaint::textures::{TextureFilter, TextureWrapMode, TexturesDelta};
use epaint::{ClippedPrimitive, ColorImage, ImageData, ImageDelta, Primitive, TextureId};
use gg_core::Result;
use gg_gpu::{
    Blend, Device, Format, Frame, GraphicsDesc, MAX_TEXTURE_SIZE, Pass, Pipeline, Sampler, Texture,
    TextureFormat,
};
use tracing::warn;

use crate::display::OutputLight;
use crate::pipelines::Pipelines;
use crate::view::View;
use crate::{Viewport, codes};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/egui.spv"));

/// One frame of egui's output: meshes to draw, and texture changes to apply first. The renderer
/// takes them, leaving them empty.
pub struct EguiFrame<'a> {
    pub primitives: &'a [ClippedPrimitive],
    pub textures: &'a mut TexturesDelta,
    /// Physical pixels per egui point.
    pub pixels_per_point: f32,
}

impl EguiFrame<'_> {
    /// Whether it has no primitives to draw.
    pub(crate) fn is_empty(&self) -> bool {
        self.primitives.is_empty()
    }

    /// Whether it paints a [`ViewCallback`].
    pub(crate) fn draws_view(&self) -> bool {
        (self.primitives.iter()).any(|clipped| match &clipped.primitive {
            Primitive::Callback(callback) => callback.callback.is::<ViewCallback>(),
            Primitive::Mesh(_) => false,
        })
    }
}

/// Shows the game's view where the main window's UI paints it, as an egui `PaintCallback`.
///
/// The view sits at the callback's rect's top left, at the view's size. It is clipped like the UI
/// clips the callback, and drawn in the UI's order. So the view can be a panel among the UI's,
/// under some and over others, rather than at [`RenderData::viewport`]'s origin under the whole UI.
///
/// [`RenderData::viewport`]: crate::RenderData::viewport
#[derive(Debug)]
pub struct ViewCallback;

impl Viewport {
    /// The pixels of `rect`, in points of `pixels_per_point` pixels, rounded as egui rounds its
    /// clip rectangles.
    pub fn from_points(rect: epaint::Rect, pixels_per_point: f32) -> Self {
        let min = (rect.min.to_vec2() * pixels_per_point).round();
        let max = (rect.max.to_vec2() * pixels_per_point).round();
        // Casts saturate, so a rect without an area has none in pixels either.
        Self {
            origin: [min.x as u32, min.y as u32],
            size: [(max.x - min.x) as u32, (max.y - min.y) as u32],
        }
    }
}

/// Draws egui's meshes and keeps the textures they sample, shared by every window's UI.
pub(crate) struct UiPass {
    device: Arc<Device>,
    /// Each is made before the first frame that draws a UI into its format.
    pipelines: Pipelines,
    textures: HashMap<TextureId, (Texture, Sampler)>,
    /// Texture changes not yet applied, in order. egui sends each change once.
    to_set: Vec<(TextureId, ImageDelta)>,
    /// Pre-allocated whole-image textures staged before `Frames::begin`, keyed by `to_set` index.
    staged: Vec<(usize, Texture)>,
    /// Textures to free once the changes before them are drawn.
    to_free: Vec<TextureId>,
}

impl UiPass {
    pub(crate) fn new(device: &Arc<Device>) -> Self {
        Self {
            device: device.clone(),
            pipelines: Pipelines::new(device, |format| {
                let blend = Blend::PremultipliedAlpha;
                GraphicsDesc::new("egui", SPIRV, c"fragment_main", format, blend)
            }),
            textures: HashMap::new(),
            to_set: Vec::new(),
            staged: Vec::new(),
            to_free: Vec::new(),
        }
    }

    /// How many pipelines it has made: one per format of target a UI was drawn into.
    pub(crate) fn pipelines(&self) -> usize {
        self.pipelines.len()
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

    /// Takes `ui`'s texture changes, for the next frame that renders.
    pub(crate) fn queue(&mut self, ui: &mut EguiFrame<'_>) {
        #[expect(
            clippy::iter_over_hash_type,
            reason = "each texture's changes keep their order, and textures change apart"
        )]
        for (id, deltas) in ui.textures.set.drain() {
            self.to_set
                .extend(deltas.into_iter().map(|delta| (id, delta)));
        }
        self.to_free.extend(ui.textures.free.drain());
    }

    /// Pre-allocates GPU images for every whole-image delta queued in `to_set` before
    /// `Frames::begin` so out-of-memory errors route through the pre-acquire skip boundary.
    pub(crate) fn prepare_textures(&mut self) -> Result<()> {
        self.staged.clear();
        for (idx, (id, delta)) in self.to_set.iter().enumerate() {
            if delta.pos.is_some() {
                continue;
            }
            let ImageData::Color(image) = &delta.image;
            let sides = 1..=MAX_TEXTURE_SIZE as usize;
            if !image.size.iter().all(|side| sides.contains(side))
                || image.pixels.len() != image.size[0] * image.size[1]
            {
                continue;
            }
            let size = [image.size[0] as u32, image.size[1] as u32];
            let name = format!("egui texture {id:?}");
            match Texture::new(
                &self.device,
                size[0],
                size[1],
                TextureFormat::Rgba8Unorm,
                false,
                &name,
            ) {
                Ok(texture) => self.staged.push((idx, texture)),
                Err(error) => {
                    self.staged.clear();
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Drops pre-allocated textures on skip or rollback while leaving `to_set` queued for retry.
    pub(crate) fn rollback_textures(&mut self) {
        self.staged.clear();
    }

    /// Arena bytes `(total, largest)` that [`write_textures`](Self::write_textures) uploads for
    /// queued texture deltas.
    pub(crate) fn texture_upload_bytes(&self) -> (u64, u64) {
        let mut total = 0u64;
        let mut largest = 0u64;
        for (_, delta) in &self.to_set {
            let ImageData::Color(image) = &delta.image;
            let bytes =
                ((image.pixels.len() * size_of::<epaint::Color32>()) as u64).next_multiple_of(16);
            total = total.saturating_add(bytes);
            largest = largest.max(bytes);
        }
        (total, largest)
    }

    /// Arena bytes `(total, largest)` that [`draw`](Self::draw) uploads for `ui`'s meshes.
    pub(crate) fn frame_upload_bytes(ui: &EguiFrame<'_>) -> (u64, u64) {
        let mut total = 0u64;
        let mut largest = 0u64;
        for clipped in ui.primitives {
            let Primitive::Mesh(mesh) = &clipped.primitive else {
                continue;
            };
            if mesh.indices.is_empty() {
                continue;
            }
            let verts =
                ((mesh.vertices.len() * size_of::<epaint::Vertex>()) as u64).next_multiple_of(16);
            let inds = ((mesh.indices.len() * size_of::<u32>()) as u64).next_multiple_of(16);
            total = total.saturating_add(verts).saturating_add(inds);
            largest = largest.max(verts).max(inds);
        }
        (total, largest)
    }

    /// Applies the queued texture changes. Must precede the frame's passes.
    pub(crate) fn write_textures(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let _zone = gg_core::zone!();
        let Self {
            device,
            textures,
            to_set,
            staged,
            ..
        } = self;
        let mut staged = staged.drain(..).peekable();
        for (idx, (id, delta)) in to_set.drain(..).enumerate() {
            let ImageData::Color(image) = &delta.image;
            let size = [image.size[0] as u32, image.size[1] as u32];
            let pixels: &[u8] = bytemuck::cast_slice(&image.pixels);
            let sampler = sampler(delta.options.magnification, delta.options.wrap_mode);
            let origin = match delta.pos {
                Some(pos) => {
                    // A patch that doesn't fit its texture changes nothing, not even its sampler.
                    if let Some((texture, _)) = textures.get(&id)
                        && !patches_texture(id, pos, image, texture.size())
                    {
                        continue;
                    }
                    pos.map(|at| at as u32)
                }
                // A whole image replaces the texture, whose size may change with it.
                None => {
                    // An image that makes no texture still removes the old texture, so what
                    // samples it draws nothing.
                    if !makes_texture(id, image.size, image.pixels.len()) {
                        textures.remove(&id);
                        continue;
                    }
                    let texture = if let Some((_, texture)) =
                        staged.next_if(|&(staged_idx, _)| staged_idx == idx)
                    {
                        texture
                    } else {
                        let name = format!("egui texture {id:?}");
                        Texture::new(
                            device,
                            size[0],
                            size[1],
                            // egui's colors are sRGB-encoded. The shader decodes them after
                            // multiplying, as egui expects.
                            TextureFormat::Rgba8Unorm,
                            // No mip levels: the texture is drawn at its size, and patches couldn't
                            // update them.
                            false,
                            &name,
                        )?
                    };
                    textures.insert(id, (texture, sampler));
                    [0, 0]
                }
            };
            // egui patches only textures it has set whole before.
            if let Some((texture, current)) = textures.get_mut(&id) {
                *current = sampler;
                frame.write_texture(texture, origin, size, pixels)?;
            }
        }
        Ok(())
    }

    /// Draws `ui`'s meshes into a target that shows `light`.
    ///
    /// `view` is given only for the main window's UI, while it has an area. The view is drawn where
    /// the UI paints a [`ViewCallback`].
    ///
    /// # Panics
    ///
    /// - If `ui` draws anything, and no pipeline was installed for the pass's target's format.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        ui: &EguiFrame<'_>,
        light: OutputLight,
        view: Option<&View<'_>>,
    ) -> Result<()> {
        let _zone = gg_core::zone!();
        if ui.primitives.is_empty() {
            return Ok(());
        }
        let ppp = ui.pixels_per_point;
        let [width, height] = pass.size();
        let screen = [width as f32 / ppp, height as f32 / ppp];
        let pipeline = self.pipelines.of(pass.format());
        // The whole target, whichever viewport drew before.
        pass.set_viewport([0, 0], [width, height]);
        pass.set_pipeline(pipeline);
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in ui.primitives
        {
            // The clip rectangle in pixels, rounded as egui's own renderers round it.
            let min_x = (clip_rect.min.x * ppp).round().clamp(0.0, width as f32) as u32;
            let min_y = (clip_rect.min.y * ppp).round().clamp(0.0, height as f32) as u32;
            let max_x = (clip_rect.max.x * ppp).round().clamp(0.0, width as f32) as u32;
            let max_y = (clip_rect.max.y * ppp).round().clamp(0.0, height as f32) as u32;
            if max_x <= min_x || max_y <= min_y {
                continue;
            }
            let clip = Viewport {
                origin: [min_x, min_y],
                size: [max_x - min_x, max_y - min_y],
            };
            let mesh = match primitive {
                Primitive::Mesh(mesh) => mesh,
                // Other callbacks need their own renderer, which the engine doesn't offer.
                Primitive::Callback(callback) => {
                    if let Some(view) = view
                        && callback.callback.is::<ViewCallback>()
                    {
                        // From the callback's top left, rounded like the engine rounds the view's
                        // rect to size its image.
                        let Viewport { origin, .. } = Viewport::from_points(callback.rect, ppp);
                        view.draw(pass, origin, light, Some(clip));
                        pass.set_viewport([0, 0], [width, height]);
                        pass.set_pipeline(pipeline);
                    }
                    continue;
                }
            };
            let Some((texture, sampler)) = self.textures.get(&mesh.texture_id) else {
                continue;
            };
            if mesh.indices.is_empty() {
                continue;
            }
            pass.set_scissor(clip.origin, clip.size);
            let vertices = pass.upload(bytemuck::cast_slice(&mesh.vertices))?;
            let indices = pass.upload(bytemuck::cast_slice(&mesh.indices))?;
            let push = Push {
                vertices: vertices.address(),
                screen_size: screen,
                texture: texture.index(),
                sampler: sampler.index(),
                space: light.space,
                white: light.white,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.draw_indexed(indices, 0, mesh.indices.len() as u32, 0, 1);
        }
        Ok(())
    }

    /// Frees the textures egui is done with, once every target's UI is drawn this frame.
    pub(crate) fn free_textures(&mut self) {
        for id in self.to_free.drain(..) {
            // Retired until the GPU is done with the frames sampling it.
            self.textures.remove(&id);
        }
    }
}

/// What the UI pass pushes before each egui mesh: `Push` in `shaders/egui.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Push {
    vertices: u64,
    /// In points.
    screen_size: [f32; 2],
    /// In the bindless set, like `sampler`.
    texture: u32,
    sampler: u32,
    /// The target's [`OutputLight`].
    space: u32,
    white: f32,
}

const _: () = {
    assert!(offset_of!(Push, vertices) == 0);
    assert!(offset_of!(Push, screen_size) == 8);
    assert!(offset_of!(Push, texture) == 16);
    assert!(offset_of!(Push, sampler) == 20);
    assert!(offset_of!(Push, space) == 24);
    assert!(offset_of!(Push, white) == 28);
    assert!(size_of::<Push>() == 32);
    assert!(size_of::<Push>() <= 128);
};

/// Whether a whole image of `size` pixels holding `pixels` makes egui's texture `id`.
///
/// It doesn't if:
///
/// - it has no pixels, so it shows nothing;
/// - a side is past [`MAX_TEXTURE_SIZE`] (egui checks only in debug builds);
/// - its pixels don't fill it, as a hand-built `ColorImage` can.
///
/// The last two warn.
fn makes_texture(id: TextureId, size: [usize; 2], pixels: usize) -> bool {
    let sides = 1..=MAX_TEXTURE_SIZE as usize;
    if !size.iter().all(|side| sides.contains(side)) {
        if !size.contains(&0) {
            warn!(
                code = codes::RENDERER_BAD_TEXTURE.as_str(),
                texture = ?id,
                "egui texture {id:?} is {}x{} pixels, but textures are 1 to {MAX_TEXTURE_SIZE} \
                 pixels a side, so it draws nothing",
                size[0],
                size[1]
            );
        }
        return false;
    }
    // Sides of at most `MAX_TEXTURE_SIZE` have a product that fits.
    if pixels != size[0] * size[1] {
        warn!(
            code = codes::RENDERER_BAD_TEXTURE.as_str(),
            texture = ?id,
            "egui texture {id:?} is {}x{} pixels, but has {pixels}, so it draws nothing",
            size[0],
            size[1]
        );
        return false;
    }
    true
}

/// Whether `image`, a patch at `pos`, patches egui's texture `id` of `texture` pixels.
///
/// It doesn't if it reaches past the texture or its pixels don't fill it. egui checks this only in
/// debug builds, and this function warns.
fn patches_texture(id: TextureId, pos: [usize; 2], image: &ColorImage, texture: [u32; 2]) -> bool {
    let size = image.size;
    let within = |axis: usize| {
        (pos[axis].checked_add(size[axis])).is_some_and(|end| end <= texture[axis] as usize)
    };
    // A patch within its texture has sides of at most `MAX_TEXTURE_SIZE`, so their product fits.
    let problem = if !within(0) || !within(1) {
        format!("reaches past its {}x{} pixels", texture[0], texture[1])
    } else if image.pixels.len() != size[0] * size[1] {
        format!("has {} pixels", image.pixels.len())
    } else {
        return true;
    };
    warn!(
        code = codes::RENDERER_BAD_TEXTURE.as_str(),
        texture = ?id,
        "a {}x{} patch of egui texture {id:?} at {pos:?} {problem}, so it changes nothing",
        size[0],
        size[1]
    );
    false
}

/// The sampler for egui's texture options.
///
/// The engine's samplers filter alike both ways, so egui's minification filter (its presets match
/// it) goes unused. Its mipmap filter goes unused too, because its textures have no mipmaps.
fn sampler(magnification: TextureFilter, wrap: TextureWrapMode) -> Sampler {
    use TextureFilter::{Linear, Nearest};
    use TextureWrapMode::{ClampToEdge, MirroredRepeat, Repeat};
    match (magnification, wrap) {
        (Linear, ClampToEdge) => Sampler::LinearClamp,
        (Nearest, ClampToEdge) => Sampler::NearestClamp,
        (Linear, Repeat) => Sampler::LinearRepeat,
        (Nearest, Repeat) => Sampler::NearestRepeat,
        (Linear, MirroredRepeat) => Sampler::LinearMirror,
        (Nearest, MirroredRepeat) => Sampler::NearestMirror,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The game's view is the central area in pixels, and has no area where the dock has the view
    /// nowhere.
    #[test]
    fn the_games_view_is_the_central_area_in_pixels() {
        let central =
            epaint::Rect::from_min_max(epaint::pos2(10.2, 31.0), epaint::pos2(400.6, 300.0));
        assert_eq!(
            Viewport::from_points(central, 1.25),
            Viewport {
                origin: [13, 39],
                size: [488, 336],
            }
        );
        let nowhere = Viewport::from_points(epaint::Rect::NOTHING, 1.5);
        assert_eq!(nowhere.size, [0, 0]);
    }

    /// An image without pixels, with a side past the largest texture, or whose pixels don't fill
    /// it, makes no texture.
    ///
    /// egui passes these on in release builds, and `gg-gpu` would panic the render thread. Every
    /// size between that its pixels fill makes a texture.
    #[test]
    fn an_image_of_no_pixels_or_too_many_or_not_filled_by_its_pixels_makes_no_texture() {
        let id = TextureId::Managed(1);
        let most = MAX_TEXTURE_SIZE as usize;
        for size in [
            [0, 0],
            [0, 16],
            [16, 0],
            [most + 1, 1],
            [1, most + 1],
            [0, most + 1],
        ] {
            assert!(!makes_texture(id, size, size[0] * size[1]), "{size:?}");
        }
        for pixels in [3, 5] {
            assert!(!makes_texture(id, [2, 2], pixels), "{pixels}");
        }
        for size in [[1, 1], [3, 1], [most, most]] {
            assert!(makes_texture(id, size, size[0] * size[1]), "{size:?}");
        }
    }

    /// A patch past its texture, or whose pixels don't fill it, patches nothing.
    ///
    /// egui passes these on in release builds, and `gg-gpu`'s write would panic the render thread.
    /// Every patch inside that its pixels fill patches the texture, including an empty one on the
    /// edge.
    #[test]
    fn a_patch_past_its_texture_or_not_filled_by_its_pixels_patches_nothing() {
        let id = TextureId::Managed(1);
        let texture = [8, 4];
        let patch = |size: [usize; 2], pixels| ColorImage {
            size,
            source_size: epaint::Vec2::ZERO,
            pixels: vec![epaint::Color32::WHITE; pixels],
        };
        for (pos, image) in [
            ([7, 0], patch([2, 1], 2)),
            ([0, 3], patch([1, 2], 2)),
            ([usize::MAX, 0], patch([1, 1], 1)),
            ([0, 0], patch([9, 1], 9)),
            ([0, 0], patch([2, 2], 3)),
            ([0, 0], patch([2, 2], 5)),
        ] {
            let patches = patches_texture(id, pos, &image, texture);
            assert!(!patches, "{pos:?}, {:?}", image.size);
        }
        for (pos, image) in [
            ([0, 0], patch([8, 4], 32)),
            ([6, 3], patch([2, 1], 2)),
            ([8, 4], patch([0, 0], 0)),
        ] {
            let patches = patches_texture(id, pos, &image, texture);
            assert!(patches, "{pos:?}, {:?}", image.size);
        }
    }
}
