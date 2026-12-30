//! What a frame draws besides UI, in runs that each render as one instanced draw.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytemuck::NoUninit;
use gg_core::math::{Mat3, Mat4, Vec2, Vec3, Vec4};
use gg_gpu::Faces;
use tracing::warn;

use crate::packed_sheets::{Part, Pieces};
use crate::{
    Circle, CutBefore, Glyph, Grid, Line, Mesh, MeshDraw, Meshes, PackedSheets, Panel, Particles,
    Shader, Shaders, Sprite, codes, halves, panel, sprite, text,
};

/// The most draws a [`Draws`] keeps. Draws past it are dropped, and counted
/// ([`Draws::dropped`]).
///
/// With [`MAX_PARAM_BYTES`], it bounds what a frame uploads for them: 144 MiB of transforms and
/// IDs, and 128 MiB of parameters, each well within any device's buffer limit (at least 1 GiB).
pub const MAX_DRAWS: usize = 1 << 21;

/// The most bytes of parameters a [`Draws`] keeps: [`MeshDraw::MAX_PARAMS`] for each of
/// [`MAX_DRAWS`], 128 MiB. A draw past it is dropped like one past [`MAX_DRAWS`].
///
/// A game's shader may take more parameters than a [`MeshDraw`] holds, so fewer of its draws fit.
pub const MAX_PARAM_BYTES: usize = MAX_DRAWS * MeshDraw::MAX_PARAMS;

/// The most joints a [`Draws`] keeps ([`Draws::skin`]): 64 MiB of matrices. A skin whose joints
/// would pass it is dropped whole, and counted ([`Draws::dropped_joints`]).
pub const MAX_JOINTS: usize = 1 << 20;

/// Warns `renderer.too_many_draws` that a frame asked for `asked` of `what`, past the `most` the
/// renderer keeps, saying what became of those `past` it.
///
/// Each of the renderer's caps warns once a run: only the first call through `warned` warns.
pub(crate) fn too_many(warned: &AtomicBool, what: &str, (most, asked): (u64, u64), past: &str) {
    if !warned.swap(true, Ordering::Relaxed) {
        warn!(
            code = codes::RENDERER_TOO_MANY_DRAWS.as_str(),
            cap = what,
            most,
            asked,
            "A frame asked for {asked} {what}, past the {most} the renderer keeps: {past}. Later \
             frames past it aren't warned of"
        );
    }
}

/// Whether each cap of a frame's draws and its canvas was warned of ([`too_many`]).
#[derive(Default)]
pub(crate) struct Capped {
    draws: AtomicBool,
    params: AtomicBool,
    canvas: AtomicBool,
    canvas_params: AtomicBool,
    joints: AtomicBool,
}

impl Capped {
    /// Warns of what `draws` and `canvas` dropped past [`MAX_DRAWS`], [`MAX_PARAM_BYTES`] and
    /// [`MAX_JOINTS`], once a run for each cap.
    ///
    /// A cap is warned of when the frame asked past it, so a frame stopped by one cap may also be
    /// warned of the other.
    pub(crate) fn warn(&self, draws: &Draws, canvas: &Draws) {
        let names = ["draws", "bytes of draws' parameters"];
        warn_draws(draws, [&self.draws, &self.params], names);
        let names = ["canvas draws", "bytes of canvas draws' parameters"];
        warn_draws(canvas, [&self.canvas, &self.canvas_params], names);
        for drawn in [draws, canvas] {
            if drawn.dropped_joints > 0 {
                let asked = drawn.joints.len().saturating_add(drawn.dropped_joints) as u64;
                let (most, past) = (MAX_JOINTS as u64, "the skins past it draw as bound");
                too_many(&self.joints, "skin joints", (most, asked), past);
            }
        }
    }
}

/// Warns through `warned` of each cap that `drawn` asked past: [`MAX_DRAWS`], then
/// [`MAX_PARAM_BYTES`], named `what`.
fn warn_draws(drawn: &Draws, [draws, params]: [&AtomicBool; 2], [what, what_params]: [&str; 2]) {
    let past = "the later ones don't draw";
    let asked = drawn.len().saturating_add(drawn.dropped) as u64;
    let most = MAX_DRAWS as u64;
    if asked > most {
        too_many(draws, what, (most, asked), past);
    }
    let asked = drawn.params.len().saturating_add(drawn.dropped_params) as u64;
    let most = MAX_PARAM_BYTES as u64;
    if asked > most {
        too_many(params, what_params, (most, asked), past);
    }
}

/// What a frame draws besides UI: meshes, each with a shader for its vertex type, that shader's
/// parameters, a transform and an ID.
///
/// - Opaque draws come first, in any order, each hiding what's behind it. Those that blend follow
///   in order. They draw over those before, and over what's opaque where it isn't nearer.
/// - Each run of consecutive draws of one mesh and shader, with the same [`Faces`] and
///   [`clip`](Self::clip), renders as one instanced draw. That holds at any transforms, IDs and
///   parameters, textures among them. A mesh with levels of detail draws once per level its
///   instances draw at.
/// - Draws draw both faces, except those of a material that isn't double-sided.
/// - An ID is a 64-bit number the view writes where the draw shows, and
///   [picks](crate::PixelPick) read it back. It's an entity's for a draw of the world's, and 0 for
///   none, as [`push`](Self::push), [`push_sprite`](Self::push_sprite) and
///   [`push_circle`](Self::push_circle) give.
/// - The renderer's [`Scene`](crate::Scene) draws where [`draw_scene`](Self::draw_scene) says, or
///   else first. Skinned meshes draw where the frame's skins move them ([`skin`](Self::skin)).
///   Emitters' particles draw among those that blend, where
///   [`push_particles`](Self::push_particles) puts them.
/// - It keeps at most [`MAX_DRAWS`] draws, [`MAX_PARAM_BYTES`] bytes of their parameters and
///   [`MAX_JOINTS`] joints. From the first draw that doesn't fit, it keeps no more draws or
///   emitters until cleared: they're dropped from the end, the draws counted
///   ([`dropped`](Self::dropped)). A skin that doesn't fit is dropped whole. The renderer warns
///   `renderer.too_many_draws` once a run for each cap.
///
/// Its sprites and emitters name parts of trimmed sheets as of the whole ones, and it draws what
/// their textures hold ([`set_packed_sheets`](Self::set_packed_sheets)).
///
/// Clearing keeps its memory, so a frame that draws no more than the last allocates nothing.
#[derive(Debug, Default, PartialEq)]
pub struct Draws {
    pub(crate) runs: Vec<Run>,
    /// The run the scene draws before, if any.
    pub(crate) scene_at: Option<usize>,
    pub(crate) transforms: Vec<Mat4>,
    /// Every draw's ID as its low and high halves, which shaders write.
    pub(crate) ids: Vec<[u32; 2]>,
    pub(crate) params: Vec<u8>,
    /// The skinned meshes the frame moves, each with its joints' range in `joints`.
    pub(crate) skins: Vec<(u32, Range<usize>)>,
    pub(crate) joints: Vec<Mat4>,
    /// Every emitter's particles, each drawn in its run's place.
    pub(crate) particles: Vec<Particles>,
    /// Kept sprites' slots, each run's drawn in its place ([`extend_kept_sprites`]).
    ///
    /// [`extend_kept_sprites`]: Self::extend_kept_sprites
    pub(crate) slots: Vec<u32>,
    /// How far kept sprites are on their way ([`set_kept_alpha`](Self::set_kept_alpha)); `None`
    /// for 1.
    kept_alpha: Option<f32>,
    /// The clip of the draws pushed from here on ([`clip`](Self::clip)), and whether the next draw
    /// starts a run of its own.
    clip: Option<[Vec2; 2]>,
    split: bool,
    /// Draws dropped since the last clear, and their bytes of parameters. Once it drops one, it
    /// keeps no more.
    dropped: usize,
    dropped_params: usize,
    /// Joints dropped past [`MAX_JOINTS`] since the last clear, with their skins.
    dropped_joints: usize,
    /// Where [`reserve`](Self::reserve)'s callers since the last clear may have ended.
    promised: Promised,
    /// The textures that are trimmed sheets, if any is
    /// ([`set_packed_sheets`](Self::set_packed_sheets)).
    pub(crate) packed: Option<Arc<PackedSheets>>,
}

/// Ends of a [`Draws`]' runs, draws and parameters' bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Promised {
    runs: usize,
    draws: usize,
    params: usize,
}

/// What a caller may draw next, for [`Draws::reserve`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Room {
    /// Glyphs, in `texts` calls of [`Draws::extend_glyphs`].
    pub glyphs: usize,
    pub texts: usize,
    /// [`Draws::push_panel`]'s.
    pub panels: usize,
    /// [`Draws::push_sprite`]'s.
    pub sprites: usize,
}

/// Consecutive draws of one mesh and shader with the same faces and clip: one instanced draw's
/// instances.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Run {
    pub(crate) mesh: u32,
    pub(crate) shader: u32,
    pub(crate) faces: Faces,
    /// Where its draws show ([`Draws::clip`]), if they're clipped.
    pub(crate) clip: Option<[Vec2; 2]>,
    /// Its draws' range in `Draws::transforms` and `Draws::ids`.
    pub(crate) instances: Range<usize>,
    /// Their range in `Draws::params`.
    pub(crate) params: Range<usize>,
    /// For an emitter's particles: their index in `Draws::particles`.
    ///
    /// The particles draw in place of the run's draws, and the run has none. They draw on the
    /// engine's quad with the sprite shader.
    pub(crate) particles: Option<usize>,
    /// For kept sprites: their slots' range in `Draws::slots`.
    ///
    /// They draw in place of the run's draws, and the run has none, as particles do. They draw on
    /// the engine's quad with the kept sprite shader.
    pub(crate) slots: Option<Range<usize>>,
}

impl Run {
    /// A run of no draws yet, of `mesh` with `shader` drawing `faces`, not clipped.
    pub(crate) fn of(mesh: u32, shader: u32, faces: Faces) -> Self {
        Self {
            mesh,
            shader,
            faces,
            clip: None,
            instances: 0..0,
            params: 0..0,
            particles: None,
            slots: None,
        }
    }
}

/// Where a [`Draws`] ended, which [`Draws::take_back`] returns it to.
#[derive(Clone, Copy, Debug)]
pub struct DrawsMark {
    runs: usize,
    /// The last run's ends, in instances and parameter bytes.
    last: Option<(usize, usize)>,
    transforms: usize,
    slots: usize,
    params: usize,
    split: bool,
    dropped: (usize, usize),
}

/// Room for sprites at the end of a [`Draws`], from [`Draws::sprite_slots`], to fill on any
/// thread.
pub struct SpriteSlots<'a> {
    transforms: &'a mut [Mat4],
    ids: &'a mut [[u32; 2]],
    /// Each slot's [`sprite::Params`], as bytes.
    params: &'a mut [u8],
    packed: Option<&'a PackedSheets>,
}

impl<'a> SpriteSlots<'a> {
    /// How many slots there are.
    pub fn len(&self) -> usize {
        self.transforms.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.transforms.is_empty()
    }

    /// The slots before `mid`, and those from it.
    ///
    /// # Panics
    ///
    /// - If `mid` is past the slots.
    pub fn split_at(self, mid: usize) -> (SpriteSlots<'a>, SpriteSlots<'a>) {
        let (transforms, more_transforms) = self.transforms.split_at_mut(mid);
        let (ids, more_ids) = self.ids.split_at_mut(mid);
        let (params, more_params) = self.params.split_at_mut(mid * size_of::<sprite::Params>());
        let packed = self.packed;
        (
            SpriteSlots {
                transforms,
                ids,
                params,
                packed,
            },
            SpriteSlots {
                transforms: more_transforms,
                ids: more_ids,
                params: more_params,
                packed,
            },
        )
    }

    /// Fills slot `slot` with `sprite`, placed by `transform`, with the ID `id`, as
    /// [`Draws::extend_sprites`] would draw it.
    ///
    /// Returns whether the slot holds all of it. One that shows several cells of a trimmed sheet
    /// takes a draw for each, so its slot holds the first.
    ///
    /// # Panics
    ///
    /// - If `slot` is past the slots.
    #[inline]
    pub fn set(&mut self, slot: usize, transform: Mat4, sprite: &Sprite, id: u64) -> bool {
        match self.packed {
            None => {
                self.put(slot, transform, &sprite.params(), id);
                true
            }
            Some(packed) => self.put_pieces(slot, packed.pieces(transform, sprite), id, |it, _| {
                it.params()
            }),
        }
    }

    /// Fills slot `slot` like [`set`](Self::set), the sprite's colors times its `corners`' light,
    /// as [`Draws::extend_shaded_sprites`] would draw it.
    ///
    /// # Panics
    ///
    /// - If `slot` is past the slots.
    pub fn set_shaded(
        &mut self,
        slot: usize,
        transform: Mat4,
        sprite: &Sprite,
        corners: [Vec3; 4],
        id: u64,
    ) {
        match self.packed {
            None => self.put(slot, transform, &sprite.params_in(corners), id),
            Some(packed) => {
                let pieces = packed.pieces(transform, sprite);
                self.put_pieces(slot, pieces, id, |it, part| it.params_in(part.lit(corners)));
            }
        }
    }

    /// Fills slot `slot` with the first of `pieces`, or nothing if it has none. Returns whether that
    /// was all.
    fn put_pieces(
        &mut self,
        slot: usize,
        mut pieces: Pieces<'_>,
        id: u64,
        params: impl FnOnce(&Sprite, &Part) -> sprite::Params,
    ) -> bool {
        match pieces.next() {
            Some((at, piece, part)) => self.put(slot, at, &params(&piece, &part), id),
            None => {
                self.transforms[slot] = Mat4::ZERO;
                self.ids[slot] = halves(id);
            }
        }
        pieces.next().is_none()
    }

    fn put(&mut self, slot: usize, transform: Mat4, params: &sprite::Params, id: u64) {
        let bytes = size_of::<sprite::Params>();
        self.transforms[slot] = transform;
        self.ids[slot] = halves(id);
        self.params[slot * bytes..(slot + 1) * bytes].copy_from_slice(bytemuck::bytes_of(params));
    }
}

impl Draws {
    /// Draws `mesh` with `shader`, which reads its vertex type and takes `params`.
    ///
    /// It draws among the opaque, first, or in its turn if it blends. `transform` takes the mesh's
    /// space to the world's. Its ID is 0.
    pub fn push<V, P: NoUninit>(
        &mut self,
        mesh: Mesh<V>,
        shader: Shader<V, P>,
        transform: Mat4,
        params: P,
    ) {
        self.push_with_id(mesh, shader, transform, params, 0);
    }

    /// [`push`](Self::push), with the ID `id`.
    fn push_with_id<V, P: NoUninit>(
        &mut self,
        mesh: Mesh<V>,
        shader: Shader<V, P>,
        transform: Mat4,
        params: P,
        id: u64,
    ) {
        if !self.keeps_one(size_of::<P>()) {
            return;
        }
        let (instance, start) = (self.transforms.len(), self.params.len());
        self.transforms.push(transform);
        self.ids.push(halves(id));
        self.params.extend_from_slice(bytemuck::bytes_of(&params));
        self.extend_run(mesh.index, shader.index, Faces::Both, instance, start);
    }

    /// Draws `draw`'s mesh with its shader and parameters, like [`push`](Self::push), with the ID
    /// `id`.
    ///
    /// A material that isn't double-sided draws only its mesh's fronts. Fronts are triangles
    /// winding counterclockwise, like glTF's, or clockwise where `transform` mirrors them.
    pub fn push_draw(&mut self, transform: Mat4, draw: &MeshDraw, id: u64) {
        if !self.keeps_one(draw.params().len()) {
            return;
        }
        let (instance, start) = (self.transforms.len(), self.params.len());
        self.transforms.push(transform);
        self.ids.push(halves(id));
        self.params.extend_from_slice(draw.params());
        let faces = if !draw.culls {
            Faces::Both
        } else if Mat3::from_mat4(transform).determinant() < 0.0 {
            Faces::Clockwise
        } else {
            Faces::CounterClockwise
        };
        self.extend_run(draw.mesh, draw.shader, faces, instance, start);
    }

    /// Draws `sprite` among those that blend ([`Sprite`]). `transform` takes its space, a unit
    /// square round the origin, to the world's. Its ID is 0.
    ///
    /// A sprite with a [cutoff](Sprite::cutoff) is cut out here, but blends.
    /// [`extend_cut_sprites`](Self::extend_cut_sprites) draws it opaque.
    pub fn push_sprite(&mut self, transform: Mat4, sprite: Sprite) {
        match self.packed.is_some() {
            false => self.push(sprite::QUAD, sprite::SHADER, transform, sprite.params()),
            true => self.extend_sprites(std::iter::once((transform, sprite, 0))),
        }
    }

    /// Hands every draw to `into` in place of its own, and starts over in the memory `into` had, its
    /// trimmed sheets as before ([`set_packed_sheets`](Self::set_packed_sheets)).
    pub fn hand_off(&mut self, into: &mut Self) {
        std::mem::swap(into, self);
        self.clear();
        self.packed.clone_from(&into.packed);
    }

    /// Whether `sprite` shows several cells of a trimmed sheet, and so takes several draws.
    pub fn spreads(&self, sprite: &Sprite) -> bool {
        let sheet = self.packed.as_deref().zip(sprite.texture);
        let sheet = sheet.and_then(|(sheets, texture)| sheets.get(texture));
        sheet.is_some_and(|sheet| sheet.parts(sprite.rect).nth(1).is_some())
    }

    /// Has the sprites and emitters drawn from here on draw trimmed sheets' textures as `sheets` say
    /// they hold them, until the next call. [`clear`](Self::clear) keeps it.
    ///
    /// A sprite of a trimmed sheet draws as smaller squares in the same place, one for each cell its
    /// rectangle reaches into that shows something. So it may take several draws, or none.
    pub fn set_packed_sheets(&mut self, sheets: &Arc<PackedSheets>) {
        let same = (self.packed.as_ref()).map_or(sheets.is_empty(), |own| Arc::ptr_eq(own, sheets));
        if !same {
            self.packed = (!sheets.is_empty()).then(|| Arc::clone(sheets));
        }
    }

    /// Draws each of `sprites`, a transform, a sprite and an ID, like
    /// [`push_sprite`](Self::push_sprite). It makes room for as many as `sprites` says it holds at
    /// least, and joins a run once for all.
    pub fn extend_sprites(&mut self, sprites: impl Iterator<Item = (Mat4, Sprite, u64)>) {
        let Some(packed) = self.packed.take() else {
            let sprites = sprites.map(|(transform, sprite, id)| (transform, sprite.params(), id));
            return self.extend_quads(sprite::SHADER, sprites);
        };
        let pieces = sprites.flat_map(|(transform, sprite, id)| {
            let pieces = packed.pieces(transform, &sprite);
            pieces.map(move |(at, piece, _)| (at, piece.params(), id))
        });
        self.extend_quads(sprite::SHADER, pieces);
        self.packed = Some(packed);
    }

    /// Makes room for `count` sprites after the draws so far, drawn like
    /// [`extend_sprites`](Self::extend_sprites), and returns the room to fill.
    ///
    /// The slots can be split and filled on several threads, in any order. A slot left unfilled
    /// draws a sprite of no size, which shows nothing. [`take_back`](Self::take_back) takes the
    /// room back.
    ///
    /// Past [`MAX_DRAWS`] or [`MAX_PARAM_BYTES`], it gives fewer slots than `count`, and counts
    /// the rest as dropped.
    pub fn sprite_slots(&mut self, count: usize) -> SpriteSlots<'_> {
        let bytes = size_of::<sprite::Params>();
        let kept = count.min(self.room(bytes));
        self.drop_draws(count - kept, bytes);
        let count = kept;
        let (instance, start) = (self.transforms.len(), self.params.len());
        self.transforms.resize(instance + count, Mat4::ZERO);
        self.ids.resize(instance + count, [0; 2]);
        self.params.resize(start + count * bytes, 0);
        if count > 0 {
            let quad = sprite::QUAD.index;
            self.extend_run(quad, sprite::SHADER.index, Faces::Both, instance, start);
        }
        SpriteSlots {
            transforms: &mut self.transforms[instance..],
            ids: &mut self.ids[instance..],
            params: &mut self.params[start..],
            packed: self.packed.as_deref(),
        }
    }

    /// Fills a layer of adjoining sprites from one sheet, filtering across their shared edges.
    ///
    /// Fill the [`sprite_slots`](Self::sprite_slots) in rows from top to bottom, left to right.
    /// Use equal, axis-aligned cells with two texels of repeated border. Rows can have gaps.
    /// If several slots share a position, only the first joins its neighbors. Horizontal links
    /// reach up to 3 slots away and vertical links up to 1,023.
    /// Only opaque samples of [`LinearClamp`](crate::Sampler::LinearClamp) sprites blend across
    /// edges, viewed straight on without TAA or scene lights.
    pub fn fill_tiles(&mut self, count: usize, fill: impl FnOnce(SpriteSlots<'_>)) {
        let slots = self.sprite_slots(count);
        fill(SpriteSlots {
            transforms: slots.transforms,
            ids: slots.ids,
            params: slots.params,
            packed: slots.packed,
        });
        sprite::link_tiles(slots.transforms, slots.params);
    }

    /// Where the draws end now, for [`take_back`](Self::take_back).
    pub fn mark(&self) -> DrawsMark {
        let last = self.runs.last();
        DrawsMark {
            runs: self.runs.len(),
            last: last.map(|run| (run.instances.end, run.params.end)),
            transforms: self.transforms.len(),
            slots: self.slots.len(),
            params: self.params.len(),
            split: self.split,
            dropped: (self.dropped, self.dropped_params),
        }
    }

    /// Takes back every draw since `mark`, and those dropped since.
    ///
    /// The draws since are those of [`sprite_slots`](Self::sprite_slots) and of the calls that push
    /// or extend meshes and quads. Particles, skins and the scene's place aren't taken back.
    ///
    /// # Panics
    ///
    /// - If draws were taken back past `mark` since it was made.
    pub fn take_back(&mut self, mark: DrawsMark) {
        assert!(
            self.runs.len() >= mark.runs && self.transforms.len() >= mark.transforms,
            "draws were taken back past the mark"
        );
        self.runs.truncate(mark.runs);
        if let (Some(run), Some((instances, params))) = (self.runs.last_mut(), mark.last) {
            (run.instances.end, run.params.end) = (instances, params);
            if let Some(slots) = &mut run.slots {
                slots.end = slots.end.min(mark.slots);
            }
        }
        self.slots.truncate(mark.slots);
        self.transforms.truncate(mark.transforms);
        self.ids.truncate(mark.transforms);
        self.params.truncate(mark.params);
        self.split = mark.split;
        (self.dropped, self.dropped_params) = mark.dropped;
    }

    /// Draws each of `sprites`, a transform, a sprite, an ID and its frame before, opaque, cut out
    /// below each sprite's [cutoff](Sprite::cutoff), or drawn whole without one.
    ///
    /// - They draw among the opaque, by the engine's cut sprite shader, which `shaders` adds when
    ///   first asked. They write depth, so each shows where it's nearest, whatever the order.
    /// - They cast the shadow-casting light's shadows, cut out alike, from where they're drawn: a
    ///   billboard casts as it faces the view.
    /// - Each moves under TAA from where its frame before drew it ([`CutBefore`]). Without one, it
    ///   moves only with the view, and all its pixels take each frame fast, as what blends does:
    ///   they shimmer at the view's offsets while moving or before a still view locks.
    /// - The view's culling keeps every one. It makes room and joins a run once for all.
    pub fn extend_cut_sprites(
        &mut self,
        shaders: &mut Shaders,
        sprites: impl ExactSizeIterator<Item = (Mat4, Sprite, u64, Option<CutBefore>)>,
    ) {
        // No sprites, no shader: asking for it would have a renderer make its pipeline.
        if sprites.len() == 0 {
            return;
        }
        let shader = shaders.sprite_cut();
        let Some(packed) = self.packed.take() else {
            let sprites = sprites.map(|(transform, sprite, id, before)| {
                (transform, sprite.cut_params(transform, before), id)
            });
            return self.extend_quads(shader, sprites);
        };
        let pieces = sprites.flat_map(|(transform, sprite, id, before)| {
            let packed = &packed;
            let pieces = packed.pieces(transform, &sprite);
            pieces.map(move |(at, piece, part)| {
                let before = packed.before(&sprite, &part, before);
                (at, piece.cut_params(at, before), id)
            })
        });
        self.extend_quads(shader, pieces);
        self.packed = Some(packed);
    }

    /// Draws each of `sprites` like [`extend_sprites`](Self::extend_sprites), each sprite's
    /// colors times a light that blends smoothly between its corners.
    ///
    /// Each sprite comes with its corners' light: linear RGB at its bottom left, bottom right, top
    /// right and top left, each channel 0 to 1, held to about 2% of its square root. Tiles lit by
    /// the light at their corners show no edges between them. A [lit](Sprite::lit) sprite takes
    /// the corners' mean instead, as its color.
    pub fn extend_shaded_sprites(
        &mut self,
        sprites: impl Iterator<Item = (Mat4, Sprite, [Vec3; 4], u64)>,
    ) {
        let Some(packed) = self.packed.take() else {
            let sprites =
                sprites.map(|(at, sprite, corners, id)| (at, sprite.params_in(corners), id));
            return self.extend_quads(sprite::SHADER, sprites);
        };
        let pieces = sprites.flat_map(|(at, sprite, corners, id)| {
            let pieces = packed.pieces(at, &sprite);
            pieces.map(move |(at, piece, part)| (at, piece.params_in(part.lit(corners)), id))
        });
        self.extend_quads(sprite::SHADER, pieces);
        self.packed = Some(packed);
    }

    /// Draws `circle` among those that blend ([`Circle`]), with the engine's circle shader.
    ///
    /// `shaders` adds the shader when first asked. `transform` takes the circle's space, where it
    /// fills a unit square round the origin, to the world's. Its ID is 0.
    pub fn push_circle(&mut self, shaders: &mut Shaders, transform: Mat4, circle: Circle) {
        self.push(sprite::QUAD, shaders.circle(), transform, circle.params());
    }

    /// Draws each of `circles` like [`push_circle`](Self::push_circle), with its ID. It makes room
    /// and joins a run once for all.
    pub fn extend_circles(
        &mut self,
        shaders: &mut Shaders,
        circles: impl ExactSizeIterator<Item = (Mat4, Circle, u64)>,
    ) {
        // No circles, no shader: asking for it would have a renderer make its pipeline.
        if circles.len() == 0 {
            return;
        }
        let circles = circles.map(|(transform, circle, id)| (transform, circle.params(), id));
        self.extend_quads(shaders.circle(), circles);
    }

    /// Draws `panel` among those that blend ([`Panel`]), with the engine's panel shader.
    ///
    /// `shaders` adds the shader when first asked. `transform` takes the panel's space, where it's
    /// its own size round the origin, to the world's. Its ID is 0.
    pub fn push_panel(&mut self, shaders: &mut Shaders, transform: Mat4, panel: &Panel) {
        self.push(sprite::QUAD, shaders.panel(), transform, panel.params());
    }

    /// Draws each of `glyphs`, a transform, a glyph and an ID, among those that blend ([`Glyph`]).
    ///
    /// It uses the engine's text shader, which `shaders` adds when first asked. It makes room and
    /// joins a run once for all. Each transform takes the glyph's unit square round the origin to
    /// the world.
    pub fn extend_glyphs(
        &mut self,
        shaders: &mut Shaders,
        glyphs: impl ExactSizeIterator<Item = (Mat4, Glyph, u64)>,
    ) {
        // No glyphs, no shader: asking for it would have a renderer make its pipeline.
        if glyphs.len() == 0 {
            return;
        }
        let glyphs = glyphs.map(|(transform, glyph, id)| (transform, glyph.params(), id));
        self.extend_quads(shaders.text(), glyphs);
    }

    /// Draws `line` among those that blend ([`Line`]), with the ID `id`: an entity's, or 0.
    ///
    /// It uses the engine's line shader, which `shaders` adds when first asked. `transform` takes
    /// the line's points' space to the world's. Its width stays in the view's pixels.
    pub fn push_line(&mut self, shaders: &mut Shaders, transform: Mat4, line: Line, id: u64) {
        self.push_with_id(sprite::QUAD, shaders.line(), transform, line.params(), id);
    }

    /// Draws `grid` among those that blend ([`Grid`]), with the engine's grid mesh and shader.
    ///
    /// `meshes` and `shaders` add the mesh and shader when first asked. `transform` takes the
    /// grid's unit square round the origin in its XY plane to the world's. Its first two columns
    /// are the square's sides, and its translation is the square's center. The grid has no ID and
    /// leaves what's under it, so picks see through it.
    pub fn push_grid(
        &mut self,
        meshes: &mut Meshes,
        shaders: &mut Shaders,
        transform: Mat4,
        grid: Grid,
    ) {
        self.push(meshes.grid(), shaders.grid(), transform, grid.params());
    }

    /// Draws the outline of a sprite's unit square that `transform` places.
    ///
    /// The outline is four lines meeting at the square's corners, in `color`, `width` pixels wide.
    /// They draw like [`push_line`](Self::push_line), with the ID `id`.
    pub fn push_rect(
        &mut self,
        shaders: &mut Shaders,
        transform: Mat4,
        color: Vec4,
        width: f32,
        id: u64,
    ) {
        let corners = sprite::CORNERS.map(|corner| corner.position);
        for (i, &from) in corners.iter().enumerate() {
            let to = corners[(i + 1) % corners.len()];
            let line = Line {
                from,
                to,
                color,
                width,
            };
            self.push_line(shaders, transform, line, id);
        }
    }

    /// Draws each of `quads`, a transform, parameters and an ID, on the engine's quad with
    /// `shader`. It makes room and joins a run once for all.
    ///
    /// The quads past [`MAX_DRAWS`] or [`MAX_PARAM_BYTES`] are dropped. They're still taken from
    /// `quads`, so whatever taking them does is done.
    fn extend_quads<P: NoUninit>(
        &mut self,
        shader: Shader<sprite::Corner, P>,
        mut quads: impl Iterator<Item = (Mat4, P, u64)>,
    ) {
        let (instance, start) = (self.transforms.len(), self.params.len());
        let room = self.room(size_of::<P>());
        let least = quads.size_hint().0.min(room);
        self.params.reserve(least * size_of::<P>());
        self.ids.reserve(least);
        let (ids, params) = (&mut self.ids, &mut self.params);
        let transforms = quads.by_ref().take(room).map(|(transform, quad, id)| {
            ids.push(halves(id));
            params.extend_from_slice(bytemuck::bytes_of(&quad));
            transform
        });
        self.transforms.extend(transforms);
        self.drop_draws(quads.count(), size_of::<P>());
        if self.transforms.len() > instance {
            let quad = sprite::QUAD.index;
            self.extend_run(quad, shader.index, Faces::Both, instance, start);
        }
    }

    /// Draws at `transform` what a draw of `run`'s, another list's, draws with `params`: its mesh by
    /// its shader, with its faces and clip, and the ID `id`.
    pub(crate) fn push_like(&mut self, run: &Run, transform: Mat4, id: u64, params: &[u8]) {
        if !self.keeps_one(params.len()) {
            return;
        }
        let (instance, start) = (self.transforms.len(), self.params.len());
        self.transforms.push(transform);
        self.ids.push(halves(id));
        self.params.extend_from_slice(params);
        self.clip = run.clip;
        self.extend_run(run.mesh, run.shader, run.faces, instance, start);
    }

    /// Draws the particles that `run`, another list's, draws, by their emitter's index there.
    pub(crate) fn push_drawn_like(&mut self, run: &Run) {
        let (instance, start) = (self.transforms.len(), self.params.len());
        self.runs.push(Run {
            instances: instance..instance,
            params: start..start,
            ..run.clone()
        });
    }

    /// Draws the kept sprites in `slots` as `run`, another list's of kept sprites, draws its own.
    pub(crate) fn push_slots_like(&mut self, run: &Run, slots: impl Iterator<Item = u32>) {
        let start = self.slots.len();
        self.slots.extend(slots);
        if self.slots.len() > start {
            self.push_drawn_like(run);
            let last = self.runs.last_mut().expect("just pushed");
            last.slots = Some(start..self.slots.len());
        }
    }

    /// Draws an emitter's `particles` among those that blend ([`Particles`]).
    ///
    /// It draws the particles alive at the frame's time, each facing the view, in the ring's order
    /// from the oldest. They test depth without writing it, and write the emitter's ID. A frame
    /// that doesn't draw an emitter, or doesn't render the view, lets go of its particles. A second
    /// draw of one emitter in a frame draws nothing. The canvas draws no particles.
    ///
    /// Once a draw has been dropped past the caps, emitters are dropped too, as later draws are.
    pub fn push_particles(&mut self, particles: Particles) {
        if self.dropped > 0 {
            return;
        }
        self.particles.push(particles);
        let (instance, start) = (self.transforms.len(), self.params.len());
        self.runs.push(Run {
            mesh: sprite::QUAD.index,
            shader: sprite::SHADER.index,
            faces: Faces::Both,
            clip: self.clip,
            instances: instance..instance,
            params: start..start,
            particles: Some(self.particles.len() - 1),
            slots: None,
        });
        self.split = false;
    }

    /// Draws the sprites kept in `slots` of the renderer's [`KeptSprites`](crate::KeptSprites), in
    /// order, among those that blend.
    ///
    /// - Each draws as [`extend_sprites`](Self::extend_sprites) would draw its record's sprite, at
    ///   the transform the frame's alpha blends ([`set_kept_alpha`](Self::set_kept_alpha)).
    /// - A slot whose record a frame's uploads didn't bring draws what the renderer last had, and a
    ///   slot never set draws nothing.
    /// - The kept sprite shader, which `shaders` adds when first asked, draws them. Consecutive
    ///   calls join a run. The view's culling keeps every one.
    /// - Past [`MAX_DRAWS`] slots, or once a draw has been dropped, they're dropped as emitters
    ///   are, uncounted.
    pub fn extend_kept_sprites(
        &mut self,
        shaders: &mut Shaders,
        slots: impl ExactSizeIterator<Item = u32>,
    ) {
        // No sprites, no shader: asking for it would have a renderer make its pipeline.
        if slots.len() == 0 || self.dropped > 0 {
            return;
        }
        let shader = shaders.sprite_kept().index;
        let start = self.slots.len();
        self.slots
            .extend(slots.take(MAX_DRAWS.saturating_sub(start)));
        let end = self.slots.len();
        if end == start {
            return;
        }
        let (instance, params) = (self.transforms.len(), self.params.len());
        let scene_last = self.scene_at == Some(self.runs.len());
        match self.runs.last_mut() {
            Some(run)
                if (run.shader, run.clip) == (shader, self.clip)
                    && run.slots.as_ref().is_some_and(|slots| slots.end == start)
                    && !scene_last
                    && !self.split =>
            {
                run.slots = Some(run.slots.take().expect("checked").start..end);
            }
            _ => self.runs.push(Run {
                mesh: sprite::QUAD.index,
                shader,
                faces: Faces::Both,
                clip: self.clip,
                instances: instance..instance,
                params: params..params,
                particles: None,
                slots: Some(start..end),
            }),
        }
        self.split = false;
    }

    /// Has the frame draw kept sprites `alpha` of the way from where each record's tick before left
    /// it to where the latest tick did, 0 to 1. 1 until set, and after a clear.
    pub fn set_kept_alpha(&mut self, alpha: f32) {
        self.kept_alpha = Some(alpha);
    }

    /// How far kept sprites are on their way ([`set_kept_alpha`](Self::set_kept_alpha)).
    pub fn kept_alpha(&self) -> f32 {
        self.kept_alpha.unwrap_or(1.0)
    }

    /// The kept sprites' slots the frame draws, each run's in order, for tests.
    #[doc(hidden)]
    pub fn kept_slots(&self) -> &[u32] {
        &self.slots
    }

    /// Every draw's transform, in order, for tests.
    #[doc(hidden)]
    pub fn transforms(&self) -> &[Mat4] {
        &self.transforms
    }

    /// Every draw's mesh, by handle, in order, for tests.
    #[doc(hidden)]
    pub fn meshes(&self) -> impl Iterator<Item = u32> {
        (self.runs.iter()).flat_map(|run| std::iter::repeat_n(run.mesh, run.instances.len()))
    }

    /// Compares draw lists for tests that check transform rounding separately.
    #[doc(hidden)]
    pub fn same_except_transforms(mut self, mut other: Self) -> bool {
        self.transforms.clear();
        other.transforms.clear();
        self == other
    }

    /// These draws with each run of kept sprites drawn as sprites instead, at the transforms
    /// `kept`'s records blend to at the frame's alpha. For tests that compare them with sprites.
    ///
    /// # Panics
    ///
    /// - If a slot drawn isn't set in `kept`.
    #[doc(hidden)]
    pub fn with_kept_drawn(&self, kept: &crate::KeptSprites) -> Draws {
        let mut drawn = Draws::default();
        let alpha = self.kept_alpha();
        let copy = |draws: &Draws, run: &Run, drawn: &mut Draws| {
            let mut one = Draws {
                runs: vec![Run {
                    instances: 0..run.instances.len(),
                    params: 0..run.params.len(),
                    particles: None,
                    slots: None,
                    ..run.clone()
                }],
                transforms: draws.transforms[run.instances.clone()].to_vec(),
                ids: draws.ids[run.instances.clone()].to_vec(),
                params: draws.params[run.params.clone()].to_vec(),
                ..Draws::default()
            };
            drawn.append(&mut one);
        };
        for (i, run) in self.runs.iter().enumerate() {
            if self.scene_at == Some(i) {
                drawn.draw_scene();
            }
            match &run.slots {
                Some(slots) => {
                    let quads = self.slots[slots.clone()].iter().map(|&slot| {
                        let record = kept.get(slot).expect("a slot drawn is set");
                        let (_, id) = record.drawn();
                        (record.transform(alpha), record.params(), id)
                    });
                    if drawn.clip != run.clip {
                        drawn.clip(run.clip);
                    }
                    // The sprite shader, taking each record's parameters as bytes.
                    let shader = Shader::<sprite::Corner, [u8; size_of::<sprite::Params>()]>::new(
                        sprite::SHADER.index,
                        false,
                    );
                    drawn.extend_quads(shader, quads);
                }
                None => match run.particles {
                    Some(index) => drawn.push_particles(self.particles[index]),
                    None => copy(self, run, &mut drawn),
                },
            }
        }
        if self.scene_at == Some(self.runs.len()) {
            drawn.draw_scene();
        }
        drawn
    }

    /// The emitters' particles the frame draws, in order, for tests.
    #[doc(hidden)]
    pub fn particles(&self) -> &[Particles] {
        &self.particles
    }

    /// Has the frame draw skinned `mesh` wherever it draws, with its vertices where `joints` carry
    /// them.
    ///
    /// The mesh is packed by [`pack_skinned`](crate::ModelMesh::pack_skinned). In skin order, each
    /// joint's matrix takes the mesh's space as the joint was bound to its space as the joint is
    /// drawn now. Each vertex blends the matrices by its weights, like glTF's skins. A frame that
    /// doesn't skin the mesh, or gives a mesh not skinned or not yet drawable, draws it as bound. A
    /// joint past those given counts as the last.
    ///
    /// A skin whose joints would take the frame's past [`MAX_JOINTS`] is dropped whole, and its
    /// mesh draws as bound.
    pub fn skin<V>(&mut self, mesh: Mesh<V>, joints: impl IntoIterator<Item = Mat4>) {
        let start = self.joints.len();
        let mut joints = joints.into_iter();
        self.joints
            .extend(joints.by_ref().take(MAX_JOINTS.saturating_sub(start)));
        let past = joints.count();
        if past > 0 {
            self.dropped_joints += self.joints.len() - start + past;
            self.joints.truncate(start);
        } else if self.joints.len() > start {
            self.skins.push((mesh.index, start..self.joints.len()));
        }
    }

    /// The skinned meshes the frame moves, by handle, with their joints' matrices, for tests.
    #[doc(hidden)]
    pub fn skins(&self) -> impl Iterator<Item = (u32, &[Mat4])> {
        (self.skins.iter()).map(|(mesh, joints)| (*mesh, &self.joints[joints.clone()]))
    }

    /// Whether a frame that draws `other` after one that drew these shows the same: the same draws,
    /// bit for bit, with no particles born.
    pub(crate) fn same(&self, other: &Draws) -> bool {
        let born = |particles: &Particles| {
            particles.fresh || particles.births.count > 0 || particles.bursts.particles() > 0
        };
        self.runs == other.runs
            && self.scene_at == other.scene_at
            && self.skins == other.skins
            && self.particles == other.particles
            && !other.particles.iter().any(born)
            && self.ids == other.ids
            && self.params == other.params
            && self.slots == other.slots
            && (self.slots.is_empty() || self.kept_alpha() == other.kept_alpha())
            && bytemuck::cast_slice::<_, u8>(&self.transforms)
                == bytemuck::cast_slice::<_, u8>(&other.transforms)
            && bytemuck::cast_slice::<_, u8>(&self.joints)
                == bytemuck::cast_slice::<_, u8>(&other.joints)
    }

    /// Takes `other`'s draws in place of its own, in the memory it has, for [`same`](Self::same).
    pub(crate) fn copy_from(&mut self, other: &Draws) {
        self.runs.clone_from(&other.runs);
        self.scene_at = other.scene_at;
        self.transforms.clone_from(&other.transforms);
        self.ids.clone_from(&other.ids);
        self.params.clone_from(&other.params);
        self.skins.clone_from(&other.skins);
        self.joints.clone_from(&other.joints);
        self.particles.clone_from(&other.particles);
        self.slots.clone_from(&other.slots);
        self.kept_alpha = other.kept_alpha;
    }

    /// Whether any of its sprites is [lit](Sprite::lit), and so reads the frame's lights.
    pub(crate) fn has_lit_sprites(&self) -> bool {
        (self.runs.iter())
            .filter(|run| run.shader == sprite::SHADER.index)
            .any(|run| sprite::any_lit(&self.params[run.params.clone()]))
    }

    /// Moves `other`'s draws after these, in order, as though drawn here. It leaves `other` empty
    /// with its memory.
    ///
    /// Past [`MAX_DRAWS`], [`MAX_PARAM_BYTES`] and [`MAX_JOINTS`], it drops and counts as drawing
    /// here would: `other`'s last draws with the emitters after the first of them, and its skins
    /// that don't fit, whole.
    pub fn append(&mut self, other: &mut Draws) {
        // Once it has dropped a draw, `other`'s first emitters come after that draw too.
        other.keep_first(self.fitting(other), self.dropped == 0);
        let dropped = std::mem::take(&mut other.dropped);
        self.count_dropped(dropped, std::mem::take(&mut other.dropped_params));
        self.dropped_joints += std::mem::take(&mut other.dropped_joints);
        if self.joints.len() + other.joints.len() <= MAX_JOINTS {
            let joint = self.joints.len();
            self.joints.append(&mut other.joints);
            (self.skins).extend(
                (other.skins.drain(..))
                    .map(|(mesh, joints)| (mesh, joint + joints.start..joint + joints.end)),
            );
        } else {
            for (mesh, joints) in other.skins.drain(..) {
                let count = joints.len();
                if self.joints.len() + count <= MAX_JOINTS {
                    let start = self.joints.len();
                    self.joints.extend_from_slice(&other.joints[joints]);
                    self.skins.push((mesh, start..self.joints.len()));
                } else {
                    self.dropped_joints += count;
                }
            }
            other.joints.clear();
        }
        let emitter = self.particles.len();
        self.particles.append(&mut other.particles);
        let slot = self.slots.len();
        self.slots.append(&mut other.slots);
        let (instance, start) = (self.transforms.len(), self.params.len());
        self.transforms.append(&mut other.transforms);
        self.ids.append(&mut other.ids);
        self.params.append(&mut other.params);
        let (scene_at, count) = (other.scene_at.take(), other.runs.len());
        for (i, run) in other.runs.drain(..).enumerate() {
            if scene_at == Some(i) {
                self.draw_scene();
            }
            let instances = instance + run.instances.start..instance + run.instances.end;
            let params = start + run.params.start..start + run.params.end;
            let particles = run.particles.map(|index| emitter + index);
            let run_slots = (run.slots.clone()).map(|range| slot + range.start..slot + range.end);
            let scene_last = self.scene_at == Some(self.runs.len());
            match self.runs.last_mut() {
                // `other`'s first run continues the last run here if both share mesh, shader,
                // faces and clip, neither is particles, the scene doesn't draw between them, and
                // no clip was set since.
                Some(last)
                    if (last.mesh, last.shader, last.faces, last.clip)
                        == (run.mesh, run.shader, run.faces, run.clip)
                        && (last.particles, particles) == (None, None)
                        && (last.slots.is_none() && run_slots.is_none())
                        && !scene_last
                        && !self.split =>
                {
                    last.instances.end = instances.end;
                    last.params.end = params.end;
                }
                _ => self.runs.push(Run {
                    instances,
                    params,
                    particles,
                    slots: run_slots,
                    ..run
                }),
            }
            self.split = false;
        }
        if scene_at == Some(count) {
            self.draw_scene();
        }
        (other.clip, other.split) = (None, false);
    }

    /// How many more draws of `each` bytes of parameters it keeps within [`MAX_DRAWS`] and
    /// [`MAX_PARAM_BYTES`]: none once it has dropped one.
    fn room(&self, each: usize) -> usize {
        if self.dropped > 0 {
            return 0;
        }
        let draws = MAX_DRAWS.saturating_sub(self.transforms.len());
        let bytes = MAX_PARAM_BYTES.saturating_sub(self.params.len());
        draws.min(bytes.checked_div(each).unwrap_or(usize::MAX))
    }

    /// Whether it keeps one more draw of `each` bytes of parameters. If not, the draw counts as
    /// dropped.
    fn keeps_one(&mut self, each: usize) -> bool {
        let keeps = self.room(each) > 0;
        if !keeps {
            self.drop_draws(1, each);
        }
        keeps
    }

    /// Counts `count` draws of `each` bytes of parameters as dropped.
    fn drop_draws(&mut self, count: usize, each: usize) {
        self.count_dropped(count, count.saturating_mul(each));
    }

    /// Counts `draws` more draws as dropped, with `params` bytes of parameters.
    fn count_dropped(&mut self, draws: usize, params: usize) {
        self.dropped = self.dropped.saturating_add(draws);
        self.dropped_params = self.dropped_params.saturating_add(params);
    }

    /// How many of `other`'s first draws it keeps after its own, within [`MAX_DRAWS`] and
    /// [`MAX_PARAM_BYTES`]: none once it has dropped one.
    ///
    /// A run cut short keeps an even share of its parameters for each draw kept, as
    /// [`keep_first`](Self::keep_first) cuts it.
    fn fitting(&self, other: &Draws) -> usize {
        if self.dropped > 0 {
            return 0;
        }
        let mut draws = MAX_DRAWS.saturating_sub(self.transforms.len());
        let mut bytes = MAX_PARAM_BYTES.saturating_sub(self.params.len());
        let mut fit = 0;
        for run in &other.runs {
            let count = run.instances.len();
            if count <= draws && run.params.len() <= bytes {
                fit += count;
                draws -= count;
                bytes -= run.params.len();
                continue;
            }
            // It doesn't fit, so it has draws: only draws hold parameters.
            let each = run.params.len() / count;
            let room = draws.min(bytes.checked_div(each).unwrap_or(usize::MAX));
            // Fewer than all of its draws, even where they don't hold their parameters evenly.
            return fit + room.min(count - 1);
        }
        fit
    }

    /// Keeps only its first `n` draws, and counts the rest as dropped.
    ///
    /// A run across the `n`th draw ends there. The runs after go, emitters' particles among them,
    /// and the scene's place past them comes back to the end. Emitters pushed after the `n`th draw
    /// and before the first dropped stay if `emitters_at_n`.
    fn keep_first(&mut self, n: usize, emitters_at_n: bool) {
        let len = self.transforms.len();
        if len <= n && emitters_at_n {
            return;
        }
        let held = self.params.len();
        // Runs cover the draws and their parameters in order, a run of particles covering none.
        let mut kept = self.runs.partition_point(|run| run.instances.start < n);
        // Particles pushed after exactly `n` draws came before the first dropped. Particles after
        // a run across the `n`th draw came after it.
        while emitters_at_n && (self.runs.get(kept)).is_some_and(|run| run.instances == (n..n)) {
            kept += 1;
        }
        let mut params = (self.runs.get(kept)).map_or(self.params.len(), |run| run.params.start);
        self.runs.truncate(kept);
        if let Some(run) = self.runs.last_mut()
            && run.instances.end > n
        {
            // The run across the `n`th draw, so it has draws. Each holds its shader's bytes of
            // parameters.
            let each = run.params.len() / run.instances.len();
            run.instances.end = n;
            run.params.end = run.params.start + (n - run.instances.start) * each;
            params = run.params.end;
        }
        self.transforms.truncate(n);
        self.ids.truncate(n);
        self.params.truncate(params);
        self.count_dropped(len.saturating_sub(n), held - params);
        // A run of particles draws the emitter pushed with it, so emitters go in the runs' order.
        let last = self.runs.iter().rev().find_map(|run| run.particles);
        self.particles.truncate(last.map_or(0, |last| last + 1));
        // Kept sprites' slots likewise.
        let last = (self.runs.iter().rev()).find_map(|run| run.slots.as_ref().map(|s| s.end));
        self.slots.truncate(last.unwrap_or(0));
        if let Some(at) = &mut self.scene_at {
            *at = (*at).min(self.runs.len());
        }
    }

    /// Adds the draws from `instance` on, their parameters from `start`, of `mesh` with `shader`
    /// drawing `faces`.
    ///
    /// They join the last run if it's of them and of the clip set before it. Otherwise they form a
    /// run of their own.
    fn extend_run(&mut self, mesh: u32, shader: u32, faces: Faces, instance: usize, start: usize) {
        let scene_last = self.scene_at == Some(self.runs.len());
        match self.runs.last_mut() {
            Some(run)
                if (run.mesh, run.shader, run.faces, run.clip)
                    == (mesh, shader, faces, self.clip)
                    && run.particles.is_none()
                    && run.slots.is_none()
                    && !scene_last
                    && !self.split =>
            {
                run.instances.end = self.transforms.len();
                run.params.end = self.params.len();
            }
            _ => self.runs.push(Run {
                mesh,
                shader,
                faces,
                clip: self.clip,
                instances: instance..self.transforms.len(),
                params: start..self.params.len(),
                particles: None,
                slots: None,
            }),
        }
        self.split = false;
    }

    /// Has the draws pushed from here on show only within `clip` until the next call.
    ///
    /// `clip` is a rectangle in the XY plane their transforms take them to, least corner then
    /// greatest. What falls outside the box round where the view shows the rectangle isn't drawn,
    /// like a scrolling list hides what's scrolled out. `None` clips nothing.
    ///
    /// Each call starts a run, so [`place`](Self::place) can place the clip with its draws. The
    /// clip is a scissor on the run, not a rectangle in each instance that every canvas shader
    /// would test. So a UI's list or text field is one scissored instanced draw per mesh and
    /// shader. The view's culling ignores clips.
    pub fn clip(&mut self, clip: Option<[Vec2; 2]>) {
        (self.clip, self.split) = (clip, true);
    }

    /// Has the renderer's [`Scene`](crate::Scene) draw here: over the draws so far and under those
    /// after, except where what's opaque is nearer. The last place called is the scene's.
    pub fn draw_scene(&mut self) {
        self.scene_at = Some(self.runs.len());
    }

    /// How many draws there are: one per mesh drawn.
    pub fn len(&self) -> usize {
        self.transforms.len()
    }

    /// How many draws were dropped past [`MAX_DRAWS`] or [`MAX_PARAM_BYTES`] since the last
    /// [`clear`](Self::clear).
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// How many joints were dropped past [`MAX_JOINTS`] since the last [`clear`](Self::clear),
    /// with their skins.
    pub fn dropped_joints(&self) -> usize {
        self.dropped_joints
    }

    /// Moves draws `draws`, counted from the first, `by` in the space they're in. Clips stay.
    ///
    /// # Panics
    ///
    /// - If `draws` reaches past them.
    pub fn translate(&mut self, draws: Range<usize>, by: Vec3) {
        let along = Mat4::from_translation(by);
        for at in &mut self.transforms[draws] {
            *at = along * *at;
        }
    }

    /// Places draws `draws`, counted from the first, in the space `transform` takes theirs to.
    ///
    /// Each draw's transform becomes `transform` times its own. The clip of each run starting among
    /// them becomes the box round its corners, transformed. Runs don't change otherwise, so a
    /// mirroring `transform` leaves a culling draw culling the faces it did.
    ///
    /// # Panics
    ///
    /// - If `draws` reaches past them.
    pub fn place(&mut self, draws: Range<usize>, transform: Mat4) {
        for run in &mut self.runs {
            if let Some([least, most]) = &mut run.clip
                && draws.contains(&run.instances.start)
            {
                let [a, b] = [*least, *most].map(|at| transform.transform_point3(at.extend(0.0)));
                (*least, *most) = (a.min(b).truncate(), a.max(b).truncate());
            }
        }
        for at in &mut self.transforms[draws] {
            *at = transform * *at;
        }
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Forgets every draw, and those dropped.
    pub fn clear(&mut self) {
        self.runs.clear();
        self.scene_at = None;
        self.transforms.clear();
        self.ids.clear();
        self.params.clear();
        self.skins.clear();
        self.joints.clear();
        self.particles.clear();
        self.slots.clear();
        self.kept_alpha = None;
        (self.clip, self.split) = (None, false);
        (self.dropped, self.dropped_params, self.dropped_joints) = (0, 0, 0);
        self.promised = Promised::default();
    }

    /// Makes room for `room` after what it holds and what earlier calls made room for since the
    /// last [`clear`](Self::clear), drawn or not, with as much again to spare.
    ///
    /// So a caller that draws no more than it made room for allocates nothing, wherever the
    /// callers before it ended. The room stays within [`MAX_DRAWS`] and [`MAX_PARAM_BYTES`].
    pub fn reserve(&mut self, room: Room) {
        let Room {
            glyphs,
            texts,
            panels,
            sprites,
        } = room;
        let quads = glyphs.saturating_add(panels).saturating_add(sprites);
        let bytes = (glyphs.saturating_mul(size_of::<text::Params>()))
            .saturating_add(panels.saturating_mul(size_of::<panel::Params>()))
            .saturating_add(sprites.saturating_mul(size_of::<sprite::Params>()));
        // Each text, panel and sprite starts a run at most, and each such run has a draw.
        let runs = texts.saturating_add(panels).saturating_add(sprites);
        let promised = &mut self.promised;
        let end = |promised: usize, len: usize, more: usize, most: usize| {
            promised.max(len).saturating_add(more).min(most)
        };
        promised.runs = end(promised.runs, self.runs.len(), runs, MAX_DRAWS);
        promised.draws = end(promised.draws, self.transforms.len(), quads, MAX_DRAWS);
        promised.params = end(promised.params, self.params.len(), bytes, MAX_PARAM_BYTES);
        let Promised {
            runs,
            draws,
            params,
        } = *promised;
        hold(&mut self.runs, runs, MAX_DRAWS);
        hold(&mut self.transforms, draws, MAX_DRAWS);
        hold(&mut self.ids, draws, MAX_DRAWS);
        hold(&mut self.params, params, MAX_PARAM_BYTES);
    }
}

/// Makes `vec` hold `end` items without growing: twice as many when it's short, to at most `most`.
fn hold<T>(vec: &mut Vec<T>, end: usize, most: usize) {
    if vec.capacity() < end {
        vec.reserve((2 * end).min(most).saturating_sub(vec.len()));
    }
}

#[cfg(test)]
mod tests {
    use std::iter;

    use gg_core::math::{Vec3, Vec4};

    use super::*;
    use crate::{GridLines, Material, Materials, ModelVertex, Texture, circle, grid, line};

    /// Each run's mesh, shader and draws.
    fn runs(draws: &Draws) -> Vec<(u32, u32, Range<usize>)> {
        let run = |run: &Run| (run.mesh, run.shader, run.instances.clone());
        draws.runs.iter().map(run).collect()
    }

    #[test]
    fn consecutive_draws_of_one_mesh_with_one_shader_are_one_run() {
        let square = Mesh::<[f32; 3]>::new(1);
        let triangle = Mesh::<[f32; 3]>::new(2);
        let flat = Shader::<[f32; 3], Vec4>::new(1, true);
        let other = Shader::<[f32; 3], Vec4>::new(2, true);
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let (red, green, blue) = (Vec4::X, Vec4::Y, Vec4::Z);
        let mut draws = Draws::default();
        // Sprites of three textures, which share a run.
        for (x, index) in [0, 5, 6].into_iter().enumerate() {
            let texture = Texture { index };
            let sprite = Sprite {
                texture: Some(texture),
                ..Sprite::default()
            };
            draws.push_sprite(at(x as f32), sprite);
        }
        draws.push(square, flat, at(3.0), red);
        draws.push(square, flat, at(4.0), green);
        // Another mesh, then another shader.
        draws.push(triangle, flat, at(5.0), blue);
        draws.push(triangle, other, at(6.0), red);
        // Back to sprites, after the rest, then more of them at once, which join their run.
        draws.push_sprite(at(7.0), Sprite::default());
        let more = [(8.0, 8), (9.0, 9 | 1 << 32)].map(|(x, id)| (at(x), Sprite::default(), id));
        draws.extend_sprites(more.into_iter());
        // A draw without its types joins a run of its mesh and shader, like one with them does.
        draws.push(triangle, other, at(10.0), green);
        draws.push_draw(at(11.0), &MeshDraw::new(triangle, other, blue), u64::MAX);
        draws.push(triangle, other, at(12.0), red);
        assert_eq!(
            runs(&draws),
            [
                (0, 0, 0..3),
                (1, 1, 3..5),
                (2, 1, 5..6),
                (2, 2, 6..7),
                (0, 0, 7..10),
                (2, 2, 10..13)
            ]
        );
        // A run's transforms and parameters are its own draws'.
        let squares = &draws.runs[1];
        assert_eq!(
            draws.transforms[squares.instances.clone()],
            [at(3.0), at(4.0)]
        );
        let colors = [red, green];
        let colors: &[u8] = bytemuck::cast_slice(&colors);
        assert_eq!(&draws.params[squares.params.clone()], colors);
        let sprites = draws.runs[0].params.clone();
        assert_eq!(sprites, 0..3 * size_of::<sprite::Params>());
        let triangles = &draws.runs[5];
        let colors = [green, blue, red];
        let colors: &[u8] = bytemuck::cast_slice(&colors);
        assert_eq!(&draws.params[triangles.params.clone()], colors);
        let sprites = draws.runs[4].params.clone();
        assert_eq!(sprites.len(), 3 * size_of::<sprite::Params>());
        // Each draw's ID, as its low and high halves: 0 for those of no entity.
        let mut ids = [[0; 2]; 13];
        ids[8] = [8, 0];
        ids[9] = [9, 1];
        ids[11] = [u32::MAX; 2];
        assert_eq!(draws.ids, ids);

        draws.clear();
        assert!(draws.is_empty());
        // No sprites make no run.
        draws.extend_sprites(iter::empty());
        assert!(draws.is_empty());
        draws.push(square, flat, at(0.0), red);
        assert_eq!(runs(&draws), [(1, 1, 0..1)]);
        assert_eq!(draws.params.len(), size_of::<Vec4>());
        assert_eq!(draws.ids, [[0; 2]]);
    }

    /// Circles and lines are runs of the engine's quad with their own shaders. `Shaders` adds those
    /// shaders when first asked, and no circles ask for none. Appended draws go on in order with
    /// their IDs, the first joining the last run of the same mesh, shader and faces. The draws
    /// appended from keep only their memory.
    #[test]
    fn appended_draws_go_on_after_the_rest() {
        let mut shaders = Shaders::default();
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let line = Line {
            from: Vec3::ZERO,
            to: Vec3::X,
            color: Vec4::ONE,
            width: 2.0,
        };
        let mut draws = Draws::default();
        draws.extend_circles(&mut shaders, iter::empty());
        assert_eq!(shaders.changes.len(), 1, "the sprite shader alone");
        draws.push_sprite(at(0.0), Sprite::default());
        draws.push_circle(&mut shaders, at(1.0), Circle::default());
        let mut over = Draws::default();
        over.push_circle(&mut shaders, at(2.0), Circle::default());
        over.push_line(&mut shaders, at(3.0), line, 7);
        over.push_line(&mut shaders, at(4.0), line, 8 | 1 << 32);
        let held = [over.transforms.capacity(), over.ids.capacity()];
        draws.append(&mut over);
        // The circle shader after the sprite's, then the line's.
        assert_eq!(runs(&draws), [(0, 0, 0..1), (0, 1, 1..3), (0, 2, 3..5)]);
        assert_eq!(draws.transforms, [0.0, 1.0, 2.0, 3.0, 4.0].map(at));
        assert_eq!(draws.ids, [[0, 0], [0, 0], [0, 0], [7, 0], [8, 1]]);
        let sizes = [
            size_of::<sprite::Params>(),
            size_of::<circle::Params>(),
            size_of::<line::Params>(),
        ];
        let ends = [sizes[0], sizes[0] + 2 * sizes[1], draws.params.len()];
        let params: Vec<_> = draws.runs.iter().map(|run| run.params.end).collect();
        assert_eq!(params, ends);
        assert_eq!(ends[2] - ends[1], 2 * sizes[2]);
        assert!(over.is_empty());
        assert_eq!([over.transforms.capacity(), over.ids.capacity()], held);
    }

    /// Placing draws moves only those draws, across their runs, and the runs stay as they were.
    #[test]
    fn placed_draws_go_where_a_transform_takes_them() {
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let mut draws = Draws::default();
        let sprites = [0.0, 1.0, 2.0].map(|x| (at(x), Sprite::default(), 0));
        draws.extend_sprites(sprites.into_iter());
        draws.push_circle(&mut Shaders::default(), at(3.0), Circle::default());
        assert_eq!(draws.len(), 4);
        let before = runs(&draws);
        let scaled = Mat4::from_scale(Vec3::splat(2.0));
        draws.place(1..4, scaled);
        assert_eq!(runs(&draws), before);
        let placed = [
            at(0.0),
            scaled * at(1.0),
            scaled * at(2.0),
            scaled * at(3.0),
        ];
        assert_eq!(draws.transforms, placed);
    }

    /// A clip starts a run for the draws after it, even of the last run's mesh and shader and the
    /// same clip. Appended draws keep their runs' clips. Placing places the clips of the runs
    /// starting among the placed draws, as their corners' box, and no other's. Clearing forgets the
    /// clip.
    #[test]
    fn a_clip_starts_a_run_and_is_placed_with_its_draws() {
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let clip = [Vec2::new(0.0, 0.0), Vec2::new(10.0, 5.0)];
        let mut draws = Draws::default();
        draws.push_sprite(at(0.0), Sprite::default());
        draws.clip(Some(clip));
        draws.push_sprite(at(1.0), Sprite::default());
        draws.push_sprite(at(2.0), Sprite::default());
        draws.clip(Some(clip));
        draws.push_sprite(at(3.0), Sprite::default());
        draws.clip(None);
        draws.push_sprite(at(4.0), Sprite::default());
        assert_eq!(
            runs(&draws),
            [(0, 0, 0..1), (0, 0, 1..3), (0, 0, 3..4), (0, 0, 4..5)]
        );
        let clips: Vec<_> = draws.runs.iter().map(|run| run.clip).collect();
        assert_eq!(clips, [None, Some(clip), Some(clip), None]);
        let mut over = Draws::default();
        over.clip(Some(clip));
        over.push_sprite(at(5.0), Sprite::default());
        draws.append(&mut over);
        assert_eq!(draws.runs[4].clip, Some(clip), "appended with its clip");
        // Mirrored and doubled, from the second draw to the third: only the second run's clip.
        let mirrored = Mat4::from_scale(Vec3::new(-2.0, 2.0, 1.0));
        draws.place(1..3, mirrored);
        let placed = [Vec2::new(-20.0, 0.0), Vec2::new(0.0, 10.0)];
        let clips: Vec<_> = draws.runs.iter().map(|run| run.clip).collect();
        assert_eq!(clips, [None, Some(placed), Some(clip), None, Some(clip)]);
        draws.clear();
        draws.push_sprite(at(0.0), Sprite::default());
        assert_eq!(draws.runs[0].clip, None);
    }

    /// Grids are runs of the engine's own mesh and shader, which `Meshes` and `Shaders` add when
    /// first asked, and reuse after.
    #[test]
    fn grids_draw_with_a_mesh_and_a_shader_added_once() {
        let mut meshes = Meshes::default();
        let mut shaders = Shaders::default();
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let grid = Grid {
            first: Vec3::X,
            first_center: 0.0,
            second: Vec3::Y,
            second_center: 0.0,
            eye: Vec3::NEG_Z,
            coarsest: 3.0,
            normal: Vec3::Z,
            lines: GridLines::Crisp,
        };
        let mut draws = Draws::default();
        draws.push_grid(&mut meshes, &mut shaders, at(0.0), grid);
        draws.push_sprite(at(1.0), Sprite::default());
        draws.push_grid(&mut meshes, &mut shaders, at(2.0), grid);
        draws.push_grid(&mut meshes, &mut shaders, at(3.0), grid);
        // After the engine's quad and sprite shader, which come first.
        assert_eq!((meshes.count(), shaders.count()), (2, 2));
        assert_eq!(runs(&draws), [(1, 1, 0..1), (0, 0, 1..2), (1, 1, 2..4)]);
        let grids = draws.runs[2].params.clone();
        assert_eq!(grids.len(), 2 * size_of::<grid::Params>());
    }

    #[test]
    fn draws_that_cull_run_apart_where_their_transforms_mirror_them() {
        let mut meshes = Meshes::default();
        let mut shaders = Shaders::default();
        let mut materials = Materials::default();
        let corner = ModelVertex {
            position: Vec3::ZERO,
            uv: gg_core::math::Vec2::ZERO,
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::X,
        };
        let packed = crate::ModelMesh::pack("a", &[corner; 3], vec![0, 1, 2], Vec::new()).unwrap();
        let mesh = meshes.add_model("a", &packed).unwrap();
        let mut draw = |double_sided| {
            let material = Material {
                double_sided,
                ..Material::default()
            };
            let material = materials.add(&material);
            MeshDraw::with_material(mesh, material, &materials, &mut shaders)
        };
        let (single, double) = (draw(false), draw(true));
        let at = Mat4::from_translation(Vec3::X);
        let mirrored = Mat4::from_scale(Vec3::new(-1.0, 2.0, 1.0));
        let faces = |draws: &Draws| draws.runs.iter().map(|run| run.faces).collect::<Vec<_>>();
        let mut draws = Draws::default();
        for transform in [at, mirrored, at] {
            draws.push_draw(transform, &single, 0);
        }
        let expected = [
            Faces::CounterClockwise,
            Faces::Clockwise,
            Faces::CounterClockwise,
        ];
        assert_eq!(faces(&draws), expected);
        // Mirroring twice turns it back.
        draws.clear();
        draws.push_draw(mirrored * mirrored, &single, 0);
        assert_eq!(faces(&draws), [Faces::CounterClockwise]);
        // Draws that draw both faces, and sprites, never split for it.
        draws.clear();
        for transform in [at, mirrored, at] {
            draws.push_draw(transform, &double, 0);
        }
        for transform in [at, mirrored, at] {
            draws.push_sprite(transform, Sprite::default());
        }
        assert_eq!(faces(&draws), [Faces::Both, Faces::Both]);
        assert_eq!(runs(&draws), [(1, 1, 0..3), (0, 0, 3..6)]);
    }

    /// Sprite slots filled in any order, in parts, draw as the sprites extended in order do, and
    /// joining the last run. Taking them back leaves the draws as they were, the last run's end
    /// too.
    #[test]
    fn filled_sprite_slots_draw_as_extended_sprites() {
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let sprites: Vec<_> = (0..5)
            .map(|n| {
                let sprite = Sprite {
                    color: Vec4::new(n as f32 / 5.0, 0.5, 1.0, 1.0),
                    texture: Some(Texture { index: n }),
                    ..Sprite::default()
                };
                (at(n as f32), sprite, u64::from(n) << 33 | 7)
            })
            .collect();
        let mut extended = Draws::default();
        extended.push_circle(&mut Shaders::default(), at(-1.0), Circle::default());
        extended.extend_sprites(sprites[..2].iter().copied());
        extended.extend_sprites(sprites[2..].iter().copied());
        let mut filled = Draws::default();
        filled.push_circle(&mut Shaders::default(), at(-1.0), Circle::default());
        filled.extend_sprites(sprites[..2].iter().copied());
        let before = filled.mark();
        let (mut low, mut high) = filled.sprite_slots(3).split_at(1);
        for (slot, (transform, sprite, id)) in sprites[3..].iter().enumerate().rev() {
            high.set(slot, *transform, sprite, *id);
        }
        let (transform, sprite, id) = &sprites[2];
        low.set(0, *transform, sprite, *id);
        assert_eq!(filled, extended);
        assert_eq!(runs(&filled), [(0, 1, 0..1), (0, 0, 1..6)]);
        filled.take_back(before);
        let mut two = Draws::default();
        two.push_circle(&mut Shaders::default(), at(-1.0), Circle::default());
        two.extend_sprites(sprites[..2].iter().copied());
        assert_eq!(filled, two);
        // Room for none takes nothing.
        let before = filled.mark();
        assert!(filled.sprite_slots(0).is_empty());
        filled.take_back(before);
        assert_eq!(filled, two);
    }

    /// Sprite slots filled shaded draw as the shaded sprites extended do, lit sprites and unlit.
    #[test]
    fn shaded_sprite_slots_draw_as_extended_shaded_sprites() {
        let corners = [0.1, 0.4, 0.7, 1.0].map(|light| Vec3::new(light, 0.5, 0.25));
        let sprites: Vec<_> = (0..2)
            .map(|n| {
                let sprite = Sprite {
                    lit: n == 1,
                    texture: Some(Texture { index: n }),
                    ..Sprite::default()
                };
                let at = Mat4::from_translation(Vec3::new(n as f32, 0.0, 0.0));
                (at, sprite, corners, u64::from(n) + 1)
            })
            .collect();
        let mut extended = Draws::default();
        extended.extend_shaded_sprites(sprites.iter().copied());
        let mut filled = Draws::default();
        let mut slots = filled.sprite_slots(2);
        for (slot, (transform, sprite, corners, id)) in sprites.iter().enumerate() {
            slots.set_shaded(slot, *transform, sprite, *corners, *id);
        }
        assert_eq!(filled, extended);
    }

    /// Draws past [`MAX_DRAWS`] are dropped from the end and counted, however they come: pushed,
    /// extended, as sprite slots or appended. The runs kept end at the cap. Taking back takes the
    /// count back too, and clearing forgets it. Skins whose joints would pass [`MAX_JOINTS`] are
    /// dropped whole.
    #[test]
    fn draws_past_the_cap_are_dropped_from_the_end() {
        let mut shaders = Shaders::default();
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let sprites = |n: usize| (0..n).map(move |x| (at(x as f32), Sprite::default(), 7));
        let (square, flat) = (
            Mesh::<[f32; 3]>::new(1),
            Shader::<[f32; 3], Vec4>::new(1, true),
        );
        let sprite = size_of::<sprite::Params>();
        let mut draws = Draws::default();
        assert_eq!(draws.sprite_slots(MAX_DRAWS - 3).len(), MAX_DRAWS - 3);
        draws.push(square, flat, at(0.0), Vec4::ONE);
        draws.extend_sprites(sprites(3));
        assert_eq!((draws.len(), draws.dropped()), (MAX_DRAWS, 1));
        let (last, before) = (MAX_DRAWS - 2, MAX_DRAWS - 3);
        let kept = [
            (0, 0, 0..before),
            (1, 1, before..last),
            (0, 0, last..MAX_DRAWS),
        ];
        assert_eq!(runs(&draws), kept);
        let params = (MAX_DRAWS - 1) * sprite + size_of::<Vec4>();
        assert_eq!((draws.params.len(), draws.ids.len()), (params, MAX_DRAWS));
        // Once full, every way of drawing drops.
        draws.push(square, flat, at(1.0), Vec4::ONE);
        draws.push_draw(at(2.0), &MeshDraw::new(square, flat, Vec4::ONE), 9);
        draws.push_circle(&mut shaders, at(3.0), Circle::default());
        let circles = iter::repeat_n((at(4.0), Circle::default(), 0), 2);
        draws.extend_circles(&mut shaders, circles);
        let cut = sprites(2).map(|(at, sprite, id)| (at, sprite, id, None));
        draws.extend_cut_sprites(&mut shaders, cut);
        assert!(draws.sprite_slots(4).is_empty());
        let mut over = Draws::default();
        over.extend_sprites(sprites(5));
        draws.append(&mut over);
        assert!(over.is_empty() && over.dropped() == 0);
        assert_eq!(
            (draws.len(), draws.dropped()),
            (MAX_DRAWS, 1 + 3 + 2 + 2 + 4 + 5)
        );
        assert_eq!(runs(&draws), kept);
        assert_eq!(draws.params.len(), params);

        // Taking back takes the count back, as drawing does when it fills slots it then doesn't
        // use.
        draws.clear();
        assert_eq!(draws.dropped(), 0);
        assert_eq!(draws.sprite_slots(MAX_DRAWS - 2).len(), MAX_DRAWS - 2);
        let mark = draws.mark();
        assert_eq!(draws.sprite_slots(5).len(), 2);
        assert_eq!(draws.dropped(), 3);
        draws.take_back(mark);
        assert_eq!((draws.len(), draws.dropped()), (MAX_DRAWS - 2, 0));
        // An append keeps what fits, from the first draw appended: a sprite that joins the last
        // run, then a run of squares cut short. The scene's place after them stays.
        over.extend_sprites(sprites(1));
        over.push(square, flat, at(1.0), Vec4::ONE);
        over.push(square, flat, at(2.0), Vec4::ONE);
        over.draw_scene();
        over.push_circle(&mut shaders, at(3.0), Circle::default());
        draws.append(&mut over);
        assert_eq!((draws.len(), draws.dropped()), (MAX_DRAWS, 2));
        let last = MAX_DRAWS - 1;
        assert_eq!(runs(&draws), [(0, 0, 0..last), (1, 1, last..MAX_DRAWS)]);
        assert_eq!(draws.params.len(), last * sprite + size_of::<Vec4>());
        assert_eq!(draws.scene_at, Some(2));

        let mesh = Mesh::<[f32; 3]>::new(2);
        draws.skin(mesh, iter::repeat_n(Mat4::IDENTITY, MAX_JOINTS - 1));
        draws.skin(mesh, [Mat4::IDENTITY; 2]);
        draws.skin(mesh, [Mat4::IDENTITY]);
        assert_eq!(draws.skins().count(), 2);
        assert_eq!(
            (draws.joints.len(), draws.dropped_joints()),
            (MAX_JOINTS, 2)
        );
        over.skin(mesh, [Mat4::IDENTITY]);
        draws.append(&mut over);
        assert_eq!(
            (draws.joints.len(), draws.dropped_joints()),
            (MAX_JOINTS, 3)
        );
        assert_eq!(over.dropped_joints(), 0);
        draws.clear();
        assert_eq!((draws.dropped(), draws.dropped_joints()), (0, 0));

        // Emitters pushed before the first draw dropped stay; those after go with it.
        assert_eq!(draws.sprite_slots(MAX_DRAWS - 2).len(), MAX_DRAWS - 2);
        for (id, sprite) in (1..4).zip(sprites(3)) {
            over.extend_sprites(iter::once(sprite));
            over.push_particles(emitter(id));
        }
        draws.append(&mut over);
        assert_eq!((draws.len(), draws.dropped()), (MAX_DRAWS, 1));
        let emitters: Vec<_> = draws.particles().iter().map(|emitter| emitter.id).collect();
        assert_eq!(emitters, [1, 2]);
        let last = MAX_DRAWS - 1;
        let kept = [
            (0, 0, 0..last),
            (0, 0, last..last),
            (0, 0, last..MAX_DRAWS),
            (0, 0, MAX_DRAWS..MAX_DRAWS),
        ];
        assert_eq!(runs(&draws), kept);
        assert_eq!(draws.params.len(), MAX_DRAWS * sprite);

        // A run across the cut ends there, and the emitter after it goes with its draws.
        draws.clear();
        assert_eq!(draws.sprite_slots(MAX_DRAWS - 2).len(), MAX_DRAWS - 2);
        over.extend_sprites(sprites(5));
        over.push_particles(emitter(4));
        draws.append(&mut over);
        assert_eq!((draws.len(), draws.dropped()), (MAX_DRAWS, 3));
        assert!(draws.particles().is_empty());
        assert_eq!(runs(&draws), [(0, 0, 0..MAX_DRAWS)]);
        assert_eq!(draws.params.len(), MAX_DRAWS * sprite);
        // Once a draw is dropped, an emitter pushed is dropped as later draws are, appended or not.
        draws.push_particles(emitter(5));
        over.push_particles(emitter(6));
        over.extend_sprites(sprites(1));
        draws.append(&mut over);
        assert!(draws.particles().is_empty() && draws.runs.len() == 1);
        assert_eq!((draws.len(), draws.dropped()), (MAX_DRAWS, 3 + 1));
    }

    /// Draws whose parameters would pass [`MAX_PARAM_BYTES`] are dropped as those past
    /// [`MAX_DRAWS`] are. From the first dropped, later draws and emitters are dropped too, though
    /// they'd fit. An append keeps a run's first draws whose parameters fit. The cap is warned of
    /// alone.
    #[test]
    fn draws_past_the_cap_of_parameters_are_dropped_from_the_end() {
        type Wide = [[u8; 4096]; 16];
        let (square, wide, flat) = (
            Mesh::<[f32; 3]>::new(1),
            Shader::<[f32; 3], Wide>::new(1, true),
            Shader::<[f32; 3], Vec4>::new(2, true),
        );
        let each = size_of::<Wide>();
        let fit = MAX_PARAM_BYTES / each;
        let mut draws = Draws::default();
        draws.params.reserve_exact(MAX_PARAM_BYTES);
        for _ in 0..fit - 1 {
            draws.push(square, wide, Mat4::IDENTITY, [[1; 4096]; 16]);
        }
        let mark = draws.mark();
        draws.push(square, flat, Mat4::IDENTITY, Vec4::ONE);
        draws.push(square, wide, Mat4::IDENTITY, [[2; 4096]; 16]);
        draws.push(square, flat, Mat4::IDENTITY, Vec4::ONE);
        draws.push_particles(emitter(1));
        assert_eq!((draws.len(), draws.dropped()), (fit, 2));
        assert!(draws.particles().is_empty());
        assert_eq!(runs(&draws), [(1, 1, 0..fit - 1), (1, 2, fit - 1..fit)]);
        draws.take_back(mark);
        assert_eq!((draws.len(), draws.dropped()), (fit - 1, 0));
        // Room for one wide draw's parameters.
        let mut over = Draws::default();
        for _ in 0..3 {
            over.push(square, wide, Mat4::IDENTITY, [[3; 4096]; 16]);
        }
        over.push(square, flat, Mat4::IDENTITY, Vec4::ONE);
        draws.append(&mut over);
        assert_eq!((draws.len(), draws.dropped()), (fit, 3));
        assert_eq!(runs(&draws), [(1, 1, 0..fit)]);
        assert_eq!(draws.params.len(), MAX_PARAM_BYTES);
        assert_eq!(draws.params[MAX_PARAM_BYTES - 1], 3, "the first appended");
        let capped = Capped::default();
        capped.warn(&draws, &Draws::default());
        let warned = [&capped.draws, &capped.params].map(|flag| flag.load(Ordering::Relaxed));
        assert_eq!(warned, [false, true], "only the cap of parameters");
    }

    /// A frame's draws, its canvas and its joints past their caps are each warned of once a run:
    /// only the first frame past each sets its flag. A cap is warned of only when the frame asked
    /// past it.
    #[test]
    fn each_cap_a_frame_passes_is_warned_of_once() {
        let capped = Capped::default();
        let warned = || {
            let flags = [
                &capped.draws,
                &capped.params,
                &capped.canvas,
                &capped.canvas_params,
                &capped.joints,
            ];
            flags.map(|warned| warned.load(Ordering::Relaxed))
        };
        let (mut draws, mut canvas) = (Draws::default(), Draws::default());
        capped.warn(&draws, &canvas);
        assert_eq!(warned(), [false; 5]);
        draws.dropped = MAX_DRAWS + 1;
        capped.warn(&draws, &canvas);
        assert_eq!(warned(), [true, false, false, false, false]);
        canvas.dropped_joints = 5;
        capped.warn(&draws, &canvas);
        assert_eq!(warned(), [true, false, false, false, true]);
        (canvas.dropped, canvas.dropped_params) = (1, MAX_PARAM_BYTES + 1);
        capped.warn(&draws, &canvas);
        assert_eq!(warned(), [true, false, false, true, true]);
        (draws.dropped, draws.dropped_params) = (MAX_DRAWS + 1, MAX_PARAM_BYTES + 1);
        canvas.dropped = MAX_DRAWS + 1;
        capped.warn(&draws, &canvas);
        assert_eq!(warned(), [true; 5]);
    }

    /// Callers that draw no more than they made room for grow nothing, wherever those before them
    /// ended: the first draws nothing in one frame and all of its room in the next.
    #[test]
    fn drawing_within_the_room_made_grows_nothing() {
        let mut shaders = Shaders::default();
        let mut draws = Draws::default();
        let glyph = Glyph {
            color: Vec4::ONE,
            field: Texture { index: 0 },
            rect: [Vec2::ZERO, Vec2::ONE],
            range: 4.0,
            grow: 0.0,
            softness: 0.0,
            under: None,
        };
        // Each text, panel and sprite in a run of its own: the most runs they start.
        let draw = |draws: &mut Draws, shaders: &mut Shaders, room: Room| {
            for _ in 0..room.texts {
                draws.clip(None);
                let glyphs = iter::repeat_n((Mat4::IDENTITY, glyph, 0), room.glyphs / room.texts);
                draws.extend_glyphs(shaders, glyphs);
            }
            for _ in 0..room.panels {
                draws.clip(None);
                draws.push_panel(shaders, Mat4::IDENTITY, &Panel::default());
            }
            for _ in 0..room.sprites {
                draws.clip(None);
                draws.push_sprite(Mat4::IDENTITY, Sprite::default());
            }
        };
        let held = |draws: &Draws| {
            let (runs, transforms) = (draws.runs.capacity(), draws.transforms.capacity());
            [
                runs,
                transforms,
                draws.ids.capacity(),
                draws.params.capacity(),
            ]
        };
        let first = Room {
            glyphs: 40,
            texts: 4,
            panels: 3,
            sprites: 2,
        };
        let second = Room {
            glyphs: 60,
            texts: 6,
            panels: 5,
            sprites: 4,
        };
        draws.reserve(first);
        draws.reserve(second);
        draw(&mut draws, &mut shaders, second);
        let room = held(&draws);
        draws.clear();
        draws.reserve(first);
        draw(&mut draws, &mut shaders, first);
        draws.reserve(second);
        draw(&mut draws, &mut shaders, second);
        assert_eq!(draws.runs.len(), 4 + 3 + 2 + 6 + 5 + 4);
        assert_eq!(held(&draws), room);
    }

    /// An emitter of no particles, its ID `id`.
    fn emitter(id: u64) -> Particles {
        Particles {
            id,
            fresh: false,
            most: 1,
            now: 0.0,
            tick: 1.0 / 64.0,
            births: crate::Births::none(Mat4::IDENTITY),
            bursts: crate::Bursts::none(Mat4::IDENTITY),
            emission: crate::Emission {
                shape: crate::EmitterShape::Point,
                speed: [1.0; 2],
                lifetime: [1.0; 2],
                spin: [0.0; 2],
                acceleration: Vec3::ZERO,
                drag: 0.0,
                size: [0.1; 2],
                color: [Vec4::ONE; 2],
                texture: None,
                cells: [1, 1],
                additive: false,
                lit: false,
                stretch: 0.0,
                softness: 0.0,
            },
        }
    }
}
