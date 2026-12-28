//! The engine's own system, drawing the world's entities.

mod chunks;
pub(crate) mod colliders;
mod cut;
pub(crate) mod fog;
mod hitboxes;
mod map;
mod motor_juice;
pub(crate) mod navigation;
pub(crate) mod parallax;
pub(crate) mod particles;
mod sand;
pub(crate) mod tile_light;
pub(crate) mod tile_map;
mod tile_world;

use std::mem;
use std::ops::Range;

use gg_core::math::{DVec3, Mat4, Quat, Vec2, Vec3, Vec4};
use gg_renderer::{
    Circle, Draws, KeptSprite, KeptSprites, MAX_KEPT_SPRITES, MeshDraw, Pose, Sampler, Shaders,
    Sprite, SpriteSlots,
};
use gg_world::WorldInternal;

use self::chunks::{Chunks, Holds, Indexed, Kept, Quad, ROWS, Still};
pub(crate) use self::colliders::draw_colliders;
use self::fog::Fogs;
pub(crate) use self::hitboxes::draw_hitboxes;
pub(crate) use self::map::Map;
use self::motor_juice::Squashes;
pub(crate) use self::navigation::draw_navigation;
use self::parallax::Shifts;
use self::particles::{Clock, Emitters};
use self::sand::SandTextures;
use self::tile_light::TileLights;
use self::tile_map::Window;
use self::tile_world::{Standing, WorldsDrawn};

use crate::animation;
use crate::ecs::{ComponentId, Table};
use crate::font::Fonts;
use crate::interpolation::{self, DrawnTransforms, Past};
use crate::jobs;
use crate::opaque::checked;
use crate::placed::Placements;
use crate::registry::Assets;
use crate::skins::Skins;
use crate::tint::Shade;
use crate::transform::from_origin;
use crate::{
    BELT_STEPS, Belt, Billboard, Emissive, Entity, EntityId, Flipbook, ItemLooks, MotorJuice,
    Parallax, Parent, ParticleEmitter, Peeks, Sand, SheetClip, Stands, Text, TextEffects, Tick,
    TileMap, TileWorld, Tint, Transform, World,
};

/// The world's [`ItemLooks`]: the one of least ID, if any.
fn item_looks(world: &World) -> Option<&ItemLooks> {
    world
        .query::<(Entity, &ItemLooks)>()
        .min_by_key(|&(entity, _)| world.id(entity))
        .map(|(_, looks)| looks)
}

/// What drawing sorts and computes, kept between frames.
///
/// Keeping it means drawing allocates nothing once its buffers have grown, except for a tile
/// legend too long for its lookup (gg-sim's `tile_map::Lookup`) to hold in place. A frame that
/// changes no entity's row and no z reuses the last frame's ID order.
#[derive(Default)]
pub(crate) struct Scratch {
    /// This frame's runs of rows at one depth, back to front.
    segments: Vec<Segment>,
    /// Scratch buffer for zero-allocation LSD radix sort of `segments`.
    segment_buf: Vec<Segment>,
    /// The segments `items` were sorted from, compared with each frame's.
    last: Vec<Segment>,
    /// The matrices of root tables' rows that draw between ticks, from the frame's origin. It keeps
    /// its longest length, so the job system's threads write into it.
    blended: Vec<Mat4>,
    /// Where each table's rows start in `blended`, by table index, if they're there.
    blends: Vec<Option<usize>>,
    /// Each row drawn, in draw order.
    items: Vec<Item>,
    /// Scratch buffer for zero-allocation LSD radix sort of `items`.
    item_buf: Vec<Item>,
    /// The rows of each z and kind, back to front.
    groups: Vec<Group>,
    /// The world and its version when `items` were sorted.
    sorted: Option<(u64, u64)>,
    /// By table: its row count and the rows whose meshes aren't batched and check ([`checked`]).
    /// Both are as of the change tick in `meshes_seen`, of the world whose serial `meshes_seen`
    /// holds, and checked by `checked_by`.
    blending: Vec<(usize, Vec<u32>)>,
    meshes_seen: Option<(u64, u64)>,
    /// How many materials the run holds, which meshes' draws are checked by. The frame sets it.
    pub(crate) materials: u32,
    /// The counts of shaders handed out and of `materials` that `blending` was checked by. Once
    /// either differs, every table's blending rows are found again.
    checked_by: Option<(u32, u32)>,
    /// Whether a mesh's draw that doesn't check was warned of. Only the first is.
    warned: bool,
    emitters: Emitters,
    shifts: Shifts,
    /// The squash and stretch of juiced motors this frame ([`MotorJuice`]).
    squashes: Squashes,
    /// The fog this frame, which the minimaps read too.
    pub(crate) fogs: Fogs,
    /// The rotation this frame's view sees from, which billboards turn to.
    facing: Quat,
    /// What this frame's view sees, from the frame's origin, seen straight down: its least and
    /// most corners. Tile maps draw only the tiles it shows, and indexed sprites only those of
    /// the chunks it overlaps. `None` draws them all.
    pub(crate) view: Option<[Vec2; 2]>,
    /// The light of the maps lit by tile this frame.
    pub(crate) lights: TileLights,
    /// This frame's sprites with cutoffs, which draw opaque after the rest, in any order.
    cut: Vec<(Mat4, Sprite, u64)>,
    /// What the last frame drew of each cut sprite, for its motion and TAA.
    cut_history: cut::History,
    /// How many entities had jumped in the world as the frame before drew it
    /// ([`World::reset_interpolation`]).
    jumps: u64,
    /// The skinned entities' own meshes, and their joints. The scene draws the batched ones by them,
    /// and the world the rest.
    pub(crate) skins: Skins,
    /// The textures sand grids draw with.
    pub(crate) sand: SandTextures,
    /// Whether the world's texts don't draw
    /// ([`Context::set_texts_shown`](crate::Context::set_texts_shown)).
    pub(crate) hides_texts: bool,
    /// Root sprites by the chunk they stand in, and their quads as last drawn.
    pub(crate) chunks: Chunks,
    /// Root lines by the chunk they start in.
    lines: Chunks,
    /// Prefix sums of each line's visible items when drawing many lines on the job system's
    /// threads.
    line_offsets: Vec<usize>,
    /// Whether lines draw every row, as tables not indexed do, for tests to compare with.
    #[cfg(test)]
    lines_unindexed: bool,
    /// Whether lines' items draw sequentially on the main thread, for tests to compare with.
    #[cfg(test)]
    lines_sequential: bool,
    /// The records of the indexed sprites the GPU places, by entity slot, which the renderer keeps.
    pub(crate) kept_sprites: KeptSprites,
    /// Whether indexed sprites' quads are all drawn here, as without the GPU placing them, for
    /// tests to compare bit for bit.
    #[cfg(test)]
    quads_drawn: bool,
    /// The map zoomed-out views draw indexed sprites as.
    pub(crate) map: Map,
    /// Tile worlds' chunks lately drawn, made.
    pub(crate) tile_worlds: WorldsDrawn,
    /// The rows of indexed tables this frame draws, table by table, each table's ascending.
    /// Segments of [`By::Listed`] rows index it.
    listed: Vec<u32>,
    /// The listed rows `items` were sorted from, compared with each frame's.
    last_listed: Vec<u32>,
    /// Whether this frame culls indexed sprites by the view, and whether it draws them as the map.
    culled: bool,
    mapped: bool,
}

/// A run of one table's rows at one depth and kind.
#[derive(Clone, Copy)]
struct Segment {
    /// How far toward the view, as [`depth`] gives it: its z, seen straight down.
    z: f64,
    /// The order the segment was found in: tables in creation order, then a table's sprites,
    /// circles, texts and meshes, then its rows in order.
    order: u32,
    kind: Kind,
    table: u32,
    /// First row (or index in `Scratch::listed` for [`By::Listed`]).
    start: u32,
    /// Exclusive end row (or index in `Scratch::listed` for [`By::Listed`]).
    end: u32,
    by: By,
    /// How far from their place its rows draw: 0, or repeats of a [`Parallax`] that fills the view.
    repeat: Vec2,
}

impl Segment {
    /// Its rows, or for [`By::Listed`], their range in the scratch's listed rows.
    #[inline]
    fn rows(&self) -> Range<u32> {
        self.start..self.end
    }
}

/// What a segment's rows draw by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    /// Roots, which draw by their transforms, or between ticks by `blended`, starting where
    /// `blends` says.
    Roots,
    /// Children, which draw where placed.
    Children,
    /// An indexed table's rows the view sees, which draw their kept quads.
    Listed,
}

/// Compares z's by their bits, matching how `total_cmp` tells them apart. So a NaN equals itself.
impl PartialEq for Segment {
    fn eq(&self, other: &Self) -> bool {
        self.z.to_bits() == other.z.to_bits()
            && self.order == other.order
            && self.kind == other.kind
            && self.table == other.table
            && self.start == other.start
            && self.end == other.end
            && self.by == other.by
            && self.repeat == other.repeat
    }
}

/// What a row draws. The variants are in draw order at one depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Tiles,
    TileWorld,
    Sand,
    Sprite,
    Items,
    Circle,
    Text,
    Mesh,
    Particles,
}

const _: () = assert!((Kind::Particles as usize) < 16);

/// A row drawn. Its entity's ID orders it among the rows of its z and kind, and is the ID it draws
/// with.
#[derive(Clone, Copy)]
struct Item {
    id: EntityId,
    segment: u32,
    row: u32,
}

/// How a [`Group`]'s rows are reached when drawing.
enum GroupSource {
    /// Sorted row entries in `Scratch::items`.
    Items(Range<u32>),
    /// Segments `Group::segments` of one [`Table::is_id_sorted`] sprite table whose rows are
    /// already in ascending ID order, drawn directly without building `Scratch::items`.
    Direct { count: u32 },
}

/// The rows of one z and kind.
struct Group {
    kind: Kind,
    segments: Range<u32>,
    source: GroupSource,
}

/// Draws into `draws` every entity of `world` that has a [`Transform`] and something to draw.
///
/// Something to draw is a [`TileMap`], [`TileWorld`], [`Sprite`], [`Circle`], [`Text`],
/// [`MeshDraw`] that isn't batched, or [`ParticleEmitter`]. These draw after the renderer's scene
/// draw. The scene draw holds the batched meshes, depth-writing and glass, as [`OpaqueMeshes`] has
/// them.
///
/// - Order: back to front along the view, where the latest tick left each entity. An entity goes
///   by how far its origin is toward `facing`'s view, which seen straight down, as 2D cameras
///   see, is its z. A tile map lies flat, so it goes by its farthest corner, and a floor draws
///   before what stands on it. -0.0 and 0.0 are one depth. At one depth: tile maps, tile worlds
///   ([`WorldsDrawn::draw`]), sand, sprites,
///   circles, text, meshes, then particles. A sprite that [`Stands`] on a tile world draws with
///   the world's tiles instead. Each depth goes in entity ID order, so overlapping
///   entities keep their stacking as others come and go.
/// - A skinned mesh draws as `scratch`'s skins pose it. Except in a flat view, whose depths are
///   layers, it goes by its origin moved as far as the pose carries its model
///   ([`Skins::carried`]).
/// - A [`Billboard`]'s sprite, circle or text turns to face the view `facing` turns.
/// - A sprite with a [cutoff](Sprite::cutoff) draws opaque, writing depth and casting shadows,
///   after the rest: depth orders it. It draws with what `scratch`'s last frame drew of its ID, so
///   TAA follows it ([`cut::History`]).
/// - Particles come from `scratch`'s emitters, `alpha` of the way through the latest of `ticks`
///   ticks. See [`Emitters::emit`]. Emitters gone since an earlier frame draw their particles
///   last, until they die ([`Emitters::finish`]).
/// - Only a table's meshes that aren't batched are looked at. A mesh whose draw doesn't check
///   against `shaders` and `scratch`'s count of materials draws nothing ([`checked`]). They are
///   found again when the table's meshes or rows change, or once `shaders` hands out more or the
///   count grows.
/// - `shaders` adds the circle and text shaders on first use. Text is laid out in its font of
///   `fonts`. See [`Fonts::lay_out`].
/// - Between ticks, each entity draws `alpha` of the way from what `past` has it draw from to where
///   the tick left it. At 1, it draws where the tick left it.
/// - Each draw's ID is its entity's ID. Picks read that ID back.
/// - A sprite's, circle's or text's color, or a model mesh's base color, multiplies by its
///   entity's [`Tint`]. A model mesh's emission adds its entity's [`Emissive`]. A child's tint and
///   emissive are as `placed` has them; a root's are its own. Particles take neither.
/// - A child draws where its ancestors carry it, as `placed` has it, ordered by where the tick
///   left it. Roots are the rows of tables without a [`Parent`], and draw by their transforms.
///   Roots drawing between ticks blend first, in table order, in runs of rows the job system's
///   threads take.
/// - Matrices are from `origin`, the frame's origin, in `f32`.
/// - An entity a [`Parallax`] shifts draws shifted as seen from `view`, the
///   game's viewpoint in the world's space. Without one, nothing shifts.
/// - With `scratch`'s view, the world's rectangle a straight-down view sees, root sprites draw
///   only from the chunks it overlaps, by the index in `chunks`. Their quads are kept by row
///   between frames while nothing they're drawn from changes. With the map shown, the chunks'
///   images draw in place of their sprites, after the world's other blended draws.
/// - A depth's sprites, [`ROWS`] twice or more, fill the draws' room for them on the job system's
///   threads, in their sorted order.
///
/// Every frame it sorts runs of consecutive rows at one depth. So it's quick while a table's rows
/// at one depth stay together. Spawning at mixed depths splits runs. Despawning splits runs too,
/// because it moves the table's last row into the gap. At worst, with a depth per sprite (as a
/// tilted view's ground gives), it sorts every sprite every frame.
///
/// Each depth's rows stay sorted by ID in `scratch` while no entity's row and no depth changes.
/// Segments and shared-depth items sort by zero-allocation LSD radix sort. A single-table group
/// whose table is already in ascending ID order skips sorting, and sprite groups draw directly
/// from the table without building `items`.
///
/// [`OpaqueMeshes`]: crate::opaque::OpaqueMeshes
#[expect(
    clippy::too_many_arguments,
    reason = "what drawing the world draws by, each apart"
)]
pub(crate) fn draw_world(
    world: &World,
    past: &Past,
    placed: &Placements,
    (alpha, origin): (f32, DVec3),
    view: Option<DVec3>,
    facing: Quat,
    ticks: u64,
    draws: &mut Draws,
    shaders: &mut Shaders,
    fonts: &mut Fonts,
    scratch: &mut Scratch,
) {
    let _zone = gg_core::zone!();
    draws.set_packed_sheets(world.assets().packed().0);
    draws.draw_scene();
    scratch.facing = facing;
    scratch.emitters.begin(origin, world.scene_changes());
    let clock = Clock::new(ticks, alpha);
    scratch.segments.clear();
    scratch.blends.clear();
    scratch.blends.resize(world.tables().len(), None);
    scratch.tile_worlds.begin();
    if let Some(drawn_transforms) = DrawnTransforms::new(world, past, placed, alpha, origin) {
        let mut columns = Columns::of(world);
        columns.text = columns.text.filter(|_| !scratch.hides_texts);
        scratch.cull(&drawn_transforms, columns);
        scratch.find(&drawn_transforms, columns, shaders);
        scratch.shifts.find(&drawn_transforms, view, scratch.view);
        scratch.repeat(world);
        scratch.squashes.find(&drawn_transforms);
        scratch.fogs.find(&drawn_transforms);
        scratch
            .lights
            .find(&drawn_transforms, scratch.view, &mut scratch.tile_worlds);
        scratch.order(world);
        scratch.draw(&drawn_transforms, columns, clock, draws, shaders, fonts);
        let befores = (scratch.cut_history).find(&scratch.cut, origin, world.serial());
        let cut = scratch.cut.drain(..).zip(befores.drain(..));
        let jumps = mem::replace(&mut scratch.jumps, world.interpolation_resets());
        // What jumped since the frame before writes no motion from there.
        let jumped = |id| {
            world.interpolation_resets() != jumps && {
                let entity = EntityId::new(id).and_then(|id| world.entity(id));
                entity.is_some_and(|entity| world.jumped_since(entity, jumps))
            }
        };
        let cut =
            cut.map(|((at, sprite, id), before)| (at, sprite, id, before.filter(|_| !jumped(id))));
        draws.extend_cut_sprites(shaders, cut);
        motor_juice::draw_afterimages(&drawn_transforms, draws);
    } else {
        scratch.fogs.reset();
    }
    scratch.tile_worlds.finish();
    scratch.emitters.finish(clock, draws);
    scratch.fogs.draw_world(draws);
}

impl Scratch {
    /// Brings the chunks up to date and lists the indexed rows the view sees, if the view is seen
    /// straight down without perspective. Other views draw every row, unindexed.
    ///
    /// Lines' items draw on the map too, so their rows are listed whether it's shown or not.
    fn cull(&mut self, drawn_transforms: &DrawnTransforms<'_>, columns: Columns) {
        self.listed.clear();
        let Some(view) = self.view else {
            (self.culled, self.mapped) = (false, false);
            self.chunks.ungather();
            self.lines.ungather();
            return;
        };
        self.culled = true;
        if columns.sprite.is_some() {
            self.chunks
                .update(drawn_transforms, columns, Holds::Sprites);
        } else {
            self.chunks.clear();
        }
        #[cfg(test)]
        let columns = Columns {
            belt: columns.belt.filter(|_| !self.lines_unindexed),
            ..columns
        };
        if columns.belt.is_some() {
            let looks = item_looks(drawn_transforms.world);
            let size = looks.map_or(0.0, |looks| looks.size);
            (self.lines).update(drawn_transforms, columns, Holds::Lines(size));
        } else {
            self.lines.clear();
        }
        self.mapped = columns.sprite.is_some() && self.map.shown();
        let origin = drawn_transforms.origin.truncate();
        let view = view.map(|corner| origin + corner.as_dvec2());
        if columns.sprite.is_some() {
            self.chunks.gather(view, self.mapped, &mut self.listed);
        }
        if columns.belt.is_some() {
            self.lines.gather(view, false, &mut self.listed);
        }
    }

    /// Finds the drawn runs as `segments` and blends the roots' matrices into `blended`.
    ///
    /// A blending mesh is drawn only if its draw checks against `shaders` and the run's materials.
    fn find(
        &mut self,
        drawn_transforms: &DrawnTransforms<'_>,
        columns: Columns,
        shaders: &Shaders,
    ) {
        let (world, placed, alpha, origin) = (
            drawn_transforms.world,
            drawn_transforms.placed,
            drawn_transforms.alpha,
            drawn_transforms.origin,
        );
        let transform = drawn_transforms.transform;
        let Columns {
            tile_map,
            tile_world,
            sand,
            sprite,
            belt,
            circle,
            text,
            mesh,
            emitter,
            parent,
            stands,
            ..
        } = columns;
        let Self {
            segments,
            blended,
            blends,
            blending,
            meshes_seen,
            materials,
            checked_by,
            warned,
            facing,
            skins,
            chunks,
            lines,
            listed,
            culled,
            ..
        } = self;
        // The way toward the view. Seen straight down, depths are z's as they are.
        let back = (*facing * Vec3::Z).as_dvec3();
        let straight = back == DVec3::Z;
        let since = match *meshes_seen {
            Some((serial, tick)) if serial == world.serial() => Some(tick),
            _ => None,
        };
        *meshes_seen = Some((world.serial(), world.change_tick()));
        let checking = Some((shaders.count(), *materials));
        let recheck = mem::replace(checked_by, checking) != checking;
        blending.resize_with(world.tables().len(), Default::default);
        // How many of `blended`'s matrices this frame's roots take.
        let mut blended_len = 0;
        for (index, rows) in world.tables().iter().enumerate() {
            let Some(transforms) = rows.column::<Transform>(transform) else {
                continue;
            };
            let meshes = mesh.and_then(|id| rows.column::<MeshDraw>(id));
            // The rows whose meshes aren't batched and check. They are found again when the
            // table's meshes or rows change, or what they're checked by. A row joining marks the
            // table; a row leaving only shortens it.
            let (had, blending_rows) = &mut blending[index];
            match (meshes, mesh) {
                (Some(meshes), Some(id)) => {
                    let marks = [rows.changed(id).expect("it has meshes"), rows.joined()];
                    let marked = |tick| marks.iter().any(|marks| marks.since(tick));
                    if *had != meshes.len() || since.is_none_or(marked) || recheck {
                        let entities = rows.entities();
                        let run = (shaders, *materials);
                        let blends = (0..).zip(meshes).filter(|&(row, draw)| {
                            let entity = entities[row as usize];
                            draw.batch().is_none() && checked(world, entity, draw, run, warned)
                        });
                        blending_rows.clear();
                        blending_rows.extend(blends.map(|(row, _)| row));
                        *had = meshes.len();
                    }
                }
                _ => blending_rows.clear(),
            }
            let blending_rows = &*blending_rows;
            let drawn = [
                (Kind::Tiles, tile_map.is_some_and(|id| rows.has(id))),
                (Kind::TileWorld, tile_world.is_some_and(|id| rows.has(id))),
                (Kind::Sand, sand.is_some_and(|id| rows.has(id))),
                (
                    Kind::Sprite,
                    sprite.is_some_and(|id| rows.has(id)) && !stands.is_some_and(|id| rows.has(id)),
                ),
                (Kind::Items, belt.is_some_and(|id| rows.has(id))),
                (Kind::Circle, circle.is_some_and(|id| rows.has(id))),
                (Kind::Text, text.is_some_and(|id| rows.has(id))),
                (Kind::Mesh, !blending_rows.is_empty()),
                (Kind::Particles, emitter.is_some_and(|id| rows.has(id))),
            ];
            if drawn.iter().all(|&(_, drawn)| !drawn) {
                continue;
            }
            let table = index as u32;
            let len = transforms.len();
            let children = parent.is_some_and(|id| rows.has(id));
            let entities = rows.entities();
            // Each row's matrix as the latest tick left it. A child's is where it's placed.
            let kept = |row: usize| match children {
                true => {
                    (placed.kept(world, entities[row]))
                        .expect("a drawn entity is placed")
                        .matrix
                }
                false => transforms[row].matrix(),
            };
            // How far toward the view each row's origin is. Seen straight down, it's the z bit for
            // bit, without the matrix: a product with the axis would make an infinite x's NaN.
            let toward = |row: usize| match (straight, children) {
                (true, true) => kept(row).translation.z,
                (true, false) => transforms[row].translation.z,
                (false, _) => back.dot(kept(row).translation),
            };
            // A tile map's farthest corner. Its tiles run from its origin along +X and -Y. Seen
            // straight down, a map flat in its XY plane adds 0.
            let maps = tile_map.and_then(|id| rows.column::<TileMap>(id));
            let farthest = |row: usize| {
                let map = &maps.expect("it has tile maps")[row];
                let matrix = kept(row);
                let toward = match straight {
                    true => matrix.translation.z,
                    false => back.dot(matrix.translation),
                };
                let x = back.dot(matrix.matrix3.x_axis);
                let y = back.dot(matrix.matrix3.y_axis);
                // Counted only where it counts, because a large map's rows are long.
                let across = match x < 0.0 {
                    true => map.tiles.iter().map(|tiles| tiles.chars().count()).max(),
                    false => None,
                };
                let [across, down] = [across.unwrap_or(0) as f64, map.tiles.len() as f64];
                toward + (across * x).min(0.0) + (-down * y).min(0.0)
            };
            // An indexed table's rows the view sees, by where they are in the listed rows. Sprites
            // draw their kept quads.
            let indexed = || {
                let sprites = chunks.listed(index).map(|seen| (seen, Kind::Sprite));
                sprites.or_else(|| lines.listed(index).map(|seen| (seen, Kind::Items)))
            };
            if *culled && let Some((seen, kind)) = indexed() {
                let seen = seen.start as usize..seen.end as usize;
                let z = |at: usize| toward(listed[at] as usize);
                cut(segments, seen, z, kind, table, By::Listed);
                continue;
            }
            let by = match children {
                true => By::Children,
                false => By::Roots,
            };
            for (kind, _) in drawn.into_iter().filter(|&(_, drawn)| drawn) {
                match kind {
                    Kind::Mesh => {
                        let rows = blending_rows.iter().map(|&row| row as usize);
                        // A flat view's depths are layers, which no pose leaves.
                        let toward = |row: usize| match *culled {
                            true => toward(row),
                            false => toward(row) + back.dot(skins.carried(entities[row])),
                        };
                        cut(segments, rows, toward, kind, table, by);
                    }
                    Kind::Tiles => cut(segments, 0..len, farthest, kind, table, by),
                    _ => cut(segments, 0..len, toward, kind, table, by),
                }
            }
            if !children {
                let (from, instead) = (
                    drawn_transforms.from(index),
                    drawn_transforms.past.instead_of(index),
                );
                if from.is_some() || !instead.is_empty() {
                    let end = blended_len + len;
                    if blended.len() < end {
                        blended.resize(end, Mat4::IDENTITY);
                    }
                    let out = &mut blended[blended_len..end];
                    match from {
                        Some(from) => blend(out, &from[..len], transforms, (alpha, origin)),
                        None => {
                            for (out, local) in out.iter_mut().zip(transforms) {
                                *out = local.matrix_from(origin);
                            }
                        }
                    }
                    for &(_, row, transform) in instead {
                        out[row as usize] = transform.matrix_from(origin);
                    }
                    blends[index] = Some(blended_len);
                    blended_len = end;
                }
            }
        }
    }

    /// Adds to `segments` the rows that a [`Parallax`] draws again to fill the view, a segment for
    /// each row and repeat.
    ///
    /// Emitters' particles draw once, because an emitter steps as it draws. Indexed tables hold no
    /// parallax and no children.
    fn repeat(&mut self, world: &World) {
        let Self {
            segments, shifts, ..
        } = self;
        for index in 0..segments.len() {
            let segment = segments[index];
            let kinds = [Kind::Tiles, Kind::Sprite, Kind::Circle, Kind::Text];
            if !shifts.fills(segment.table)
                || !kinds.contains(&segment.kind)
                || segment.by == By::Listed
            {
                continue;
            }
            let entities = world.tables()[segment.table as usize].entities();
            for row in segment.rows() {
                for repeat in shifts.repeats(entities[row as usize]) {
                    segments.push(Segment {
                        order: segments.len() as u32,
                        start: row,
                        end: row + 1,
                        repeat,
                        ..segment
                    });
                }
            }
        }
    }

    /// Sorts `segments` back to front, and their rows by ID if changed.
    fn order(&mut self, world: &World) {
        let Self {
            segments,
            segment_buf,
            last,
            items,
            item_buf,
            groups,
            sorted,
            listed,
            last_listed,
            ..
        } = self;
        // Back to front, then by kind, then as they were found.
        radix_sort_segments(segments, segment_buf);
        if *sorted != Some(world.version()) || segments != last || listed != last_listed {
            let _zone = gg_core::zone!("sort");
            sort(world, segments, listed, items, item_buf, groups);
            *sorted = Some(world.version());
            last.clone_from(segments);
            last_listed.clone_from(listed);
        }
    }

    /// Brings the kept quads of the rows the view sees in indexed tables up to date on the job
    /// system's threads.
    ///
    /// A quad the GPU places is a record, set once a tick at most for a row on its way, and drawn
    /// by its entity's slot.
    fn update_kept_quads(
        &mut self,
        drawn_transforms: &DrawnTransforms<'_>,
        columns: Columns,
        gpu_places: bool,
    ) {
        let Some(sprite) = columns.sprite else {
            return;
        };
        let _zone = gg_core::zone!("keep quads");
        let (world, origin) = (drawn_transforms.world, drawn_transforms.origin);
        let transform = drawn_transforms.transform;
        let (packed, packed_serial) = world.assets().packed();
        let Columns {
            flipbook,
            tint,
            billboard,
            ..
        } = columns;
        let Self {
            shifts,
            fogs,
            facing,
            lights,
            squashes,
            chunks,
            listed,
            kept_sprites,
            ..
        } = self;
        let facing = *facing;
        let lights = &*lights;
        let tables = world.tables();
        let now = world.change_tick();
        let (alpha, quat) = (drawn_transforms.alpha, facing.to_array());
        let from_bits = [
            origin.x.to_bits(),
            origin.y.to_bits(),
            origin.z.to_bits(),
            u64::from(quat[0].to_bits()) << 32 | u64::from(quat[1].to_bits()),
            u64::from(quat[2].to_bits()) << 32 | u64::from(quat[3].to_bits()),
            u64::from(lights.any()) | u64::from(fogs.any_hidden()) << 1,
            packed_serial,
        ];
        // What changes a quad without changing its row. Two views of one change tick, from two
        // origins, keep no quads for each other.
        if chunks.kept_from != Some(from_bits) || lights.any() || fogs.any_hidden() {
            chunks.kept_epoch += 1;
            chunks.kept_from = Some(from_bits);
        }
        let epoch = chunks.kept_epoch;
        let copied = drawn_transforms.past.copied_at();
        for (index, indexed) in chunks.tables.iter_mut().enumerate() {
            indexed.all_placed = false;
            if !indexed.on || indexed.listed.is_empty() {
                continue;
            }
            let seen = &listed[indexed.listed.start as usize..indexed.listed.end as usize];
            let rows = &tables[index];
            let transforms = rows.column::<Transform>(transform).expect("indexed");
            let sprites = rows.column::<Sprite>(sprite).expect("indexed");
            let flipbooks = Flipbooks::of(world, rows, columns);
            let billboards = billboards_of(rows, billboard);
            let tints = tint.and_then(|id| rows.column::<Tint>(id));
            let from = drawn_transforms.from(index);
            let changed = |id: Option<ComponentId>| id.and_then(|id| rows.changed(id));
            let marks = [
                Some(rows.joined()),
                changed(Some(transform)),
                changed(Some(sprite)),
                changed(flipbook),
                changed(billboard),
                changed(tint),
            ];
            let table = index as u32;
            let entities = rows.entities();
            // A billboard turns to the view, which the GPU doesn't.
            let placed_here = gpu_places && billboards.is_none();
            let past = (placed_here)
                .then(|| drawn_transforms.past.from(world, index))
                .flatten();
            let unmarked = |stamp: u64, row: usize| {
                (marks.iter().flatten()).all(|marks| !marks.since(stamp) || marks.row(row) <= stamp)
            };
            // The sprite the tick left row `row` with, tinted.
            let shown = |row: usize| {
                let mut sprite = sprites[row];
                if let Some(flipbooks) = flipbooks {
                    sprite.rect = flipbooks.shown(row, &sprite);
                }
                sprite.color *= tints.map_or(Vec4::ONE, |tints| tints[row].0);
                sprite
            };
            let keep = |row: usize, kept: &mut Kept| {
                let local = &transforms[row];
                let slot = entities[row].slot();
                // A cut sprite draws opaque, as the GPU's kept sprites don't.
                if placed_here && sprites[row].cutoff.is_none() && slot < MAX_KEPT_SPRITES as usize
                {
                    // Where the copy at the tick's start had it, or where it is if it can't
                    // blend from there.
                    let from = past.map_or(*local, |past| {
                        interpolation::between(&past[row], local, 0.0)
                    });
                    let still = match from == *local {
                        true => Still::Always,
                        false => Still::Not,
                    };
                    let fresh = kept.epoch == epoch
                        && matches!(kept.quad, Quad::Placed(..))
                        && (matches!(kept.still, Still::Always) || kept.copied == copied)
                        && unmarked(kept.stamp, row);
                    if fresh {
                        return;
                    }
                    let pose = |at: &Transform| Pose {
                        translation: (at.translation - origin).as_vec3(),
                        rotation: at.rotation,
                        scale: at.scale,
                    };
                    let id = world.id(entities[row]).expect("alive").get();
                    let poses = [pose(&from), pose(local)];
                    // Some of a trimmed sheet's draw here, as the GPU's kept sprites can't.
                    if let Some(record) = KeptSprite::of_packed(poses, &shown(row), id, packed) {
                        *kept = Kept {
                            quad: Quad::Placed(record, slot as u32),
                            stamp: now,
                            epoch,
                            still,
                            copied,
                            sent: false,
                        };
                        return;
                    }
                }
                let still = match from {
                    Some(from) => match from[row] == *local {
                        true => Still::Always,
                        false => Still::Not,
                    },
                    None => Still::AtTicks,
                };
                let fresh = kept.epoch == epoch
                    && matches!(kept.quad, Quad::Drawn(..))
                    && match (kept.still, from) {
                        (Still::Always, _) | (Still::AtTicks, None) => true,
                        (Still::Not, _) | (Still::AtTicks, Some(_)) => false,
                    }
                    && unmarked(kept.stamp, row);
                if fresh {
                    return;
                }
                // As a root's quad is drawn in a frame that doesn't cull.
                let drawn = match from {
                    Some(from) => interpolation::between(&from[row], local, alpha),
                    None => *local,
                };
                let unshifted = drawn.matrix_from(origin);
                let at = match (hidden_at(tables, fogs, table, row), billboards) {
                    (true, _) => Mat4::ZERO,
                    (false, None) => shifted_at(tables, shifts, squashes, table, row, unshifted),
                    (false, Some(billboards)) => shifted_at(
                        tables,
                        shifts,
                        squashes,
                        table,
                        row,
                        billboards[row].turn(unshifted, facing),
                    ),
                };
                let mut sprite = shown(row);
                if lights.any()
                    && let Some(light) = lights.at(at.w_axis.truncate().truncate())
                {
                    sprite.color *= light.extend(1.0);
                }
                *kept = Kept {
                    quad: Quad::Drawn(at, sprite),
                    stamp: now,
                    epoch,
                    still,
                    copied: None,
                    sent: false,
                };
            };
            keep_quads(&mut indexed.kept, 0, seen, &keep);
            // Records changed go to the renderer, in the order seen.
            if placed_here {
                let mut all_placed = true;
                for &row in seen {
                    let kept = &mut indexed.kept[row as usize];
                    match &kept.quad {
                        Quad::Placed(record, slot) => {
                            if !kept.sent {
                                kept_sprites.set(*slot, *record);
                                kept.sent = true;
                            }
                        }
                        Quad::Drawn(..) => {
                            all_placed = false;
                        }
                    }
                }
                indexed.all_placed = all_placed;
            }
        }
    }

    fn draw(
        &mut self,
        drawn_transforms: &DrawnTransforms<'_>,
        columns: Columns,
        clock: Clock,
        draws: &mut Draws,
        shaders: &mut Shaders,
        fonts: &mut Fonts,
    ) {
        #[cfg(test)]
        let quads_drawn = self.quads_drawn;
        #[cfg(not(test))]
        let quads_drawn = false;
        #[cfg(test)]
        let lines_sequential = self.lines_sequential;
        // Whether the GPU places indexed sprites between ticks: it can't light them by tile, or
        // hide them in fog.
        let gpu_places = self.culled
            && columns.sprite.is_some()
            && !self.lights.any()
            && !self.fogs.any_hidden()
            && !quads_drawn;
        if self.culled && columns.sprite.is_some() {
            self.update_kept_quads(drawn_transforms, columns, gpu_places);
        }
        let Self {
            segments,
            blended,
            blends,
            items,
            groups,
            emitters,
            shifts,
            fogs,
            facing,
            view,
            lights,
            squashes,
            cut,
            skins,
            sand,
            chunks,
            line_offsets,
            map,
            tile_worlds,
            listed,
            mapped,
            ..
        } = self;
        // Seconds into the run as drawn, which plays tiles' frames.
        let seconds = clock.drawn * f64::from(Tick::SECONDS);
        let ctx = DrawCtx {
            drawn_transforms,
            world: drawn_transforms.world,
            placed: drawn_transforms.placed,
            origin: drawn_transforms.origin,
            alpha: drawn_transforms.alpha,
            transform: drawn_transforms.transform,
            facing: *facing,
            view: *view,
            tables: drawn_transforms.world.tables(),
            columns,
            segments,
            listed,
            blended,
            blends,
            indexed: &chunks.tables,
            shifts,
            squashes,
            fogs,
            lights,
            skins,
            gpu_places,
            seconds,
            #[cfg(test)]
            lines_sequential,
        };
        let mut at_hand = AtHand::default();
        // How items on lines look. Found once a frame, and only for a frame that draws lines.
        let mut looks = None;
        let _zone = gg_core::zone!("items");
        for group in groups.iter() {
            match &group.source {
                GroupSource::Direct { count } => {
                    debug_assert_eq!(group.kind, Kind::Sprite);
                    ctx.draw_sprites_direct(group.segments.clone(), *count, cut, draws, shaders);
                }
                GroupSource::Items(range) => {
                    let group_items = &items[range.start as usize..range.end as usize];
                    match group.kind {
                        Kind::Tiles => ctx.draw_tiles(group_items, &mut at_hand.tiles, draws),
                        Kind::TileWorld => ctx.draw_tile_worlds(group_items, tile_worlds, draws),
                        Kind::Sand => ctx.draw_sands(group_items, &mut at_hand.sands, sand, draws),
                        Kind::Sprite => {
                            ctx.draw_sprites(
                                group_items,
                                group.segments.clone(),
                                &mut at_hand.sprites,
                                cut,
                                draws,
                                shaders,
                            );
                        }
                        Kind::Items => {
                            ctx.draw_items(
                                group_items,
                                &mut at_hand.lines,
                                &mut looks,
                                cut,
                                line_offsets,
                                draws,
                            );
                        }
                        Kind::Circle => {
                            ctx.draw_circles(group_items, &mut at_hand.circles, draws, shaders);
                        }
                        Kind::Text => {
                            ctx.draw_texts(group_items, &mut at_hand.texts, draws, shaders, fonts);
                        }
                        Kind::Mesh => {
                            ctx.draw_meshes(group_items, &mut at_hand.meshes, draws, shaders);
                        }
                        Kind::Particles => {
                            ctx.draw_particles(
                                group_items,
                                &mut at_hand.emitters,
                                emitters,
                                clock,
                                draws,
                            );
                        }
                    }
                }
            }
        }
        if *mapped {
            map.draw(
                chunks,
                drawn_transforms.world,
                columns,
                drawn_transforms.origin,
                draws,
            );
        }
    }
}

/// Row `row` of table `table`'s matrix, shifted by parallax and squashed by a motor's juice.
#[inline]
fn shifted_at(
    tables: &[Table],
    shifts: &Shifts,
    squashes: &Squashes,
    table: u32,
    row: usize,
    matrix: Mat4,
) -> Mat4 {
    match shifts.any() || squashes.any() {
        false => matrix,
        true => {
            let entity = tables[table as usize].entities()[row];
            squashes.on(entity, shifts.on(entity, matrix))
        }
    }
}

/// Whether fog hides row `row` of table `table`'s entity this frame.
#[inline]
fn hidden_at(tables: &[Table], fogs: &Fogs, table: u32, row: usize) -> bool {
    fogs.any_hidden() && fogs.hides(tables[table as usize].entities()[row])
}

type AtHandSlot<T> = [Option<(u32, T)>; AT_HAND];
type TileCols<'a> = (
    &'a [Transform],
    &'a [TileMap],
    Drawn<'a>,
    Option<&'a [Tint]>,
);
type SandCols<'a> = (&'a [Transform], Drawn<'a>, Option<&'a [Tint]>);
type SpriteCols<'a> = (
    &'a [Transform],
    &'a [Sprite],
    Option<Flipbooks<'a>>,
    Option<&'a [Billboard]>,
    Drawn<'a>,
    Option<&'a [Tint]>,
);
type LineCols<'a> = (&'a [Transform], &'a [Belt], Drawn<'a>, Option<&'a [Tint]>);
type CircleCols<'a> = (
    &'a [Transform],
    &'a [Circle],
    Option<&'a [Billboard]>,
    Drawn<'a>,
    Option<&'a [Tint]>,
);
type TextCols<'a> = (
    &'a [Transform],
    &'a [Text],
    Option<&'a [TextEffects]>,
    Option<&'a [Billboard]>,
    Drawn<'a>,
    Option<&'a [Tint]>,
);
type MeshCols<'a> = (
    &'a [Entity],
    &'a [Transform],
    &'a [MeshDraw],
    Drawn<'a>,
    Option<&'a [Tint]>,
    Option<&'a [Emissive]>,
);
type EmitterCols<'a> = (&'a [Transform], &'a [ParticleEmitter], Drawn<'a>);

/// Segment column caches kept on the stack across groups. Each group's segments have different
/// indices.
#[derive(Default)]
struct AtHand<'a> {
    tiles: AtHandSlot<TileCols<'a>>,
    sands: AtHandSlot<SandCols<'a>>,
    sprites: AtHandSlot<SpriteCols<'a>>,
    lines: AtHandSlot<LineCols<'a>>,
    circles: AtHandSlot<CircleCols<'a>>,
    texts: AtHandSlot<TextCols<'a>>,
    meshes: AtHandSlot<MeshCols<'a>>,
    emitters: AtHandSlot<EmitterCols<'a>>,
}

/// Immutable per-frame borrows shared across [`Scratch::draw`]'s kind passes.
struct DrawCtx<'a> {
    drawn_transforms: &'a DrawnTransforms<'a>,
    world: &'a World,
    placed: &'a Placements,
    origin: DVec3,
    alpha: f32,
    transform: ComponentId,
    facing: Quat,
    view: Option<[Vec2; 2]>,
    tables: &'a [Table],
    columns: Columns,
    segments: &'a [Segment],
    listed: &'a [u32],
    blended: &'a [Mat4],
    blends: &'a [Option<usize>],
    indexed: &'a [Indexed],
    shifts: &'a Shifts,
    squashes: &'a Squashes,
    fogs: &'a Fogs,
    lights: &'a TileLights,
    skins: &'a Skins,
    gpu_places: bool,
    seconds: f64,
    #[cfg(test)]
    lines_sequential: bool,
}

impl<'a> DrawCtx<'a> {
    /// A segment's table, transforms, what its rows draw by, and its tints if it has them.
    ///
    /// Only meshes read emissives. An indexed table's listed rows draw their kept quads, or for
    /// lines, between ticks as they come, because they're few.
    #[inline]
    fn placing(&self, index: u32) -> (&'a Table, &'a [Transform], Drawn<'a>, Option<&'a [Tint]>) {
        let segment = &self.segments[index as usize];
        let table = &self.tables[segment.table as usize];
        let transforms = table.column::<Transform>(self.transform);
        let transforms = transforms.expect("it has transforms");
        let sprites = || {
            self.indexed
                .get(segment.table as usize)
                .filter(|indexed| indexed.on)
        };
        let drawn = match (segment.by, self.blends[segment.table as usize]) {
            (By::Children, _) => Drawn::Placed(table.entities()),
            (By::Listed, _) => match (
                sprites(),
                self.drawn_transforms.from(segment.table as usize),
            ) {
                (Some(sprites), _) => Drawn::Kept(&sprites.kept),
                (None, Some(from)) => Drawn::Between(from),
                (None, None) => Drawn::Transforms,
            },
            (By::Roots, Some(start)) => Drawn::Blended(&self.blended[start..]),
            (By::Roots, None) => Drawn::Transforms,
        };
        let tints = self.columns.tint.and_then(|id| table.column::<Tint>(id));
        (table, transforms, drawn, tints)
    }

    #[inline]
    fn shifted_at(&self, table: u32, row: usize, matrix: Mat4) -> Mat4 {
        shifted_at(self.tables, self.shifts, self.squashes, table, row, matrix)
    }

    /// An item's matrix as the tick or `drawn` has it, shifted by parallax and squashed by a
    /// motor's juice if at all.
    #[inline]
    fn shifted(&self, item: &Item, matrix: Mat4) -> Mat4 {
        let segment = &self.segments[item.segment as usize];
        let at = self.shifted_at(segment.table, item.row as usize, matrix);
        match segment.repeat == Vec2::ZERO {
            true => at,
            false => Mat4::from_translation(segment.repeat.extend(0.0)) * at,
        }
    }

    #[inline]
    fn hidden_at(&self, table: u32, row: usize) -> bool {
        hidden_at(self.tables, self.fogs, table, row)
    }

    /// Whether fog hides an item's entity this frame.
    #[inline]
    fn hidden(&self, item: &Item) -> bool {
        self.hidden_at(
            self.segments[item.segment as usize].table,
            item.row as usize,
        )
    }

    /// An item's matrix as drawn, before parallax shifts it.
    #[inline]
    fn unshifted(&self, transforms: &[Transform], drawn: Drawn<'_>, item: &Item) -> Mat4 {
        let row = item.row as usize;
        match drawn {
            Drawn::Transforms => transforms[row].matrix_from(self.origin),
            Drawn::Blended(blended) => blended[row],
            // As `blend` blends it.
            Drawn::Between(from) => {
                interpolation::between(&from[row], &transforms[row], self.alpha)
                    .matrix_from(self.origin)
            }
            Drawn::Kept(kept) => kept[row].matrix(self.alpha),
            Drawn::Placed(entities) => {
                let place = self.placed.drawn(self.world, entities[row]);
                from_origin(place.expect("a drawn entity is placed").matrix, self.origin)
            }
        }
    }

    /// An item's matrix as drawn, or nothing's for one fog hides, so it draws no pixels.
    #[inline]
    fn matrix(&self, transforms: &[Transform], drawn: Drawn<'_>, item: &Item) -> Mat4 {
        match self.hidden(item) {
            true => Mat4::ZERO,
            false => self.shifted(item, self.unshifted(transforms, drawn, item)),
        }
    }

    /// As [`matrix`](Self::matrix), turned to face the view where the row is a billboard.
    #[inline]
    fn turned(
        &self,
        transforms: &[Transform],
        drawn: Drawn<'_>,
        item: &Item,
        billboards: Option<&[Billboard]>,
    ) -> Mat4 {
        match (self.hidden(item), billboards) {
            (true, _) => Mat4::ZERO,
            (false, None) => self.shifted(item, self.unshifted(transforms, drawn, item)),
            (false, Some(billboards)) => {
                let at = self.unshifted(transforms, drawn, item);
                self.shifted(item, billboards[item.row as usize].turn(at, self.facing))
            }
        }
    }

    /// A row's tint: a child's is its own times its ancestors', as placed, and a root's is its
    /// own.
    #[inline]
    fn tinted(&self, tints: Option<&[Tint]>, drawn: Drawn<'_>, row: usize) -> Vec4 {
        match drawn {
            Drawn::Placed(entities) => self.placed.shade(self.world, entities[row]).tint,
            Drawn::Transforms | Drawn::Blended(_) | Drawn::Between(_) | Drawn::Kept(_) => {
                tints.map_or(Vec4::ONE, |tints| tints[row].0)
            }
        }
    }

    fn draw_tiles(
        &self,
        items: &[Item],
        at_hand: &mut AtHandSlot<TileCols<'a>>,
        draws: &mut Draws,
    ) {
        let tile_map = self.columns.tile_map.expect("a table has tile maps");
        let columns = |index: u32| {
            let (table, transforms, drawn, tints) = self.placing(index);
            let maps = table.column::<TileMap>(tile_map).expect("it has tile maps");
            (transforms, maps, drawn, tints)
        };
        for item in items {
            let (transforms, maps, drawn, tints) = found(at_hand, item.segment, columns);
            let row = item.row as usize;
            let at = self.matrix(transforms, drawn, item);
            let tint = self.tinted(tints, drawn, row);
            let window = tile_light::shown(self.view, at).unwrap_or(Window::ALL);
            let map = &maps[row];
            let described = map.sheet.and_then(|sheet| self.world.assets().sheet(sheet));
            let tiles = tile_map::sprites(map, at, (tint, described), self.seconds, window);
            let id = item.id.get();
            if tile_map::filter_tiles(described, map.sampler) && !map.legend.lookup().has_ground() {
                let light = self.lights.map(id);
                draws.fill_tiles(tiles.len(), |mut slots| {
                    for (i, (at, sprite, spot)) in tiles.take(slots.len()).enumerate() {
                        if let Some(lit) = light {
                            slots.set_shaded(i, at, &sprite, self.lights.shade(lit, spot), id);
                        } else {
                            slots.set(i, at, &sprite, id);
                        }
                    }
                });
                continue;
            }
            match self.lights.map(id) {
                Some(lit) => draws.extend_shaded_sprites(
                    tiles.map(|(at, sprite, spot)| (at, sprite, self.lights.shade(lit, spot), id)),
                ),
                None => draws.extend_sprites(tiles.map(|(at, sprite, _)| (at, sprite, id))),
            }
        }
    }

    fn draw_tile_worlds(&self, items: &[Item], tile_worlds: &mut WorldsDrawn, draws: &mut Draws) {
        for item in items {
            let (table, _, drawn, tints) = self.placing(item.segment);
            let row = item.row as usize;
            let entity = table.entities()[row];
            let tint = self.tinted(tints, drawn, row);
            let at = (self.origin, self.view);
            let standing = standing_on(self.world, self.placed, self.fogs, entity);
            let lit = (self.seconds, self.lights);
            tile_worlds.draw(self.world, entity, tint, at, lit, standing, draws);
        }
    }

    fn draw_sands(
        &self,
        items: &[Item],
        at_hand: &mut AtHandSlot<SandCols<'a>>,
        sand: &SandTextures,
        draws: &mut Draws,
    ) {
        let columns = |index: u32| {
            let (_, transforms, drawn, tints) = self.placing(index);
            (transforms, drawn, tints)
        };
        let grids = items.iter().map(|item| {
            // A grid without a texture, as one the renderer had no room for, draws no pixels.
            let Some((texture, [width, height])) = sand.texture(item.id) else {
                return (Mat4::ZERO, Sprite::default(), item.id.get());
            };
            let (transforms, drawn, tints) = found(at_hand, item.segment, columns);
            let row = item.row as usize;
            // Its cells run from its origin along +X and -Y, a unit each.
            let size = Vec3::new(width as f32, height as f32, 1.0);
            let middle = Vec3::new(size.x / 2.0, -size.y / 2.0, 0.0);
            let grid = Mat4::from_translation(middle) * Mat4::from_scale(size);
            let sprite = Sprite {
                color: self.tinted(tints, drawn, row),
                texture: Some(texture),
                sampler: Sampler::NearestClamp,
                ..Sprite::default()
            };
            (
                self.matrix(transforms, drawn, item) * grid,
                sprite,
                item.id.get(),
            )
        });
        draws.extend_sprites(grids);
    }

    /// Draws sprites of one [`Table::is_id_sorted`] table directly from its segments without
    /// building `Scratch::items`.
    fn draw_sprites_direct(
        &self,
        seg_range: Range<u32>,
        count: u32,
        cut: &mut Vec<(Mat4, Sprite, u64)>,
        draws: &mut Draws,
        shaders: &mut Shaders,
    ) {
        let segs = &self.segments[seg_range.start as usize..seg_range.end as usize];
        let count = count as usize;
        if count == 0 {
            return;
        }
        let first_seg = &segs[0];
        let table_idx = first_seg.table as usize;
        let by = first_seg.by;
        let table = &self.tables[table_idx];
        let entities = table.entities();

        // GPU-placed `all_placed` fast path: stream entity slots directly without touching `Kept`.
        if self.gpu_places
            && by == By::Listed
            && let Some(indexed) = self.indexed.get(table_idx)
            && indexed.on
            && indexed.all_placed
        {
            draws.set_kept_alpha(self.alpha);
            for seg in segs {
                let rows = &self.listed[seg.start as usize..seg.end as usize];
                let slots = rows.iter().map(|&row| {
                    let slot = entities[row as usize].slot() as u32;
                    debug_assert!(matches!(
                        indexed.kept[row as usize].quad,
                        Quad::Placed(_, kept_slot) if kept_slot == slot
                    ));
                    slot
                });
                draws.extend_kept_sprites(shaders, slots);
            }
            return;
        }

        let sprite = self.columns.sprite.expect("a table has sprites");
        let (_, transforms, drawn, tints) = self.placing(seg_range.start);
        let sprites = table.column::<Sprite>(sprite).expect("it has sprites");
        let flipbooks = Flipbooks::of(self.world, table, self.columns);
        let billboards = billboards_of(table, self.columns.billboard);
        let table_u32 = first_seg.table;

        let quad_row = |row: usize| -> (Mat4, Sprite) {
            if let Drawn::Kept(kept) = drawn {
                return match kept[row].quad {
                    Quad::Drawn(at, sprite) => (at, sprite),
                    Quad::Placed(..) => unreachable!("the GPU places it"),
                };
            }
            let mut sprite = sprites[row];
            if let Some(flipbooks) = flipbooks {
                sprite.rect = flipbooks.shown(row, &sprite);
            }
            sprite.color *= self.tinted(tints, drawn, row);
            let at = if self.hidden_at(table_u32, row) {
                Mat4::ZERO
            } else {
                let unshifted = match drawn {
                    Drawn::Transforms => transforms[row].matrix_from(self.origin),
                    Drawn::Blended(blended) => blended[row],
                    Drawn::Between(from) => {
                        interpolation::between(&from[row], &transforms[row], self.alpha)
                            .matrix_from(self.origin)
                    }
                    Drawn::Kept(kept) => kept[row].matrix(self.alpha),
                    Drawn::Placed(entities) => {
                        let place = self.placed.drawn(self.world, entities[row]);
                        from_origin(place.expect("a drawn entity is placed").matrix, self.origin)
                    }
                };
                match billboards {
                    None => self.shifted_at(table_u32, row, unshifted),
                    Some(billboards) => self.shifted_at(
                        table_u32,
                        row,
                        billboards[row].turn(unshifted, self.facing),
                    ),
                }
            };
            if self.lights.any()
                && let Some(light) = self.lights.at(at.w_axis.truncate().truncate())
            {
                sprite.color *= light.extend(1.0);
            }
            (at, sprite)
        };

        // Mixed placed and drawn rows in an indexed table (e.g., cut sprites or slots past cap).
        if self.gpu_places
            && by == By::Listed
            && let Some(indexed) = self.indexed.get(table_idx)
            && indexed.on
        {
            let kept = &indexed.kept;
            for seg in segs {
                let mut rest = &self.listed[seg.start as usize..seg.end as usize];
                while !rest.is_empty() {
                    let on_gpu = matches!(kept[rest[0] as usize].quad, Quad::Placed(..));
                    let run_len = rest
                        .iter()
                        .position(|&row| {
                            matches!(kept[row as usize].quad, Quad::Placed(..)) != on_gpu
                        })
                        .unwrap_or(rest.len());
                    let (chunk, after) = rest.split_at(run_len);
                    rest = after;
                    if on_gpu {
                        let slots = chunk.iter().map(|&row| match kept[row as usize].quad {
                            Quad::Placed(_, slot) => slot,
                            Quad::Drawn(..) => unreachable!("checked placed"),
                        });
                        draws.set_kept_alpha(self.alpha);
                        draws.extend_kept_sprites(shaders, slots);
                    } else {
                        if chunk.len() >= 2 * ROWS {
                            let mark = draws.mark();
                            let slots = draws.sprite_slots(chunk.len());
                            let fitting = &chunk[..slots.len()];
                            if fill_sprites_direct_listed(
                                fitting, entities, self.world, slots, &quad_row,
                            ) == 0
                            {
                                continue;
                            }
                            draws.take_back(mark);
                        }
                        draws.extend_sprites(chunk.iter().filter_map(|&row| {
                            let row = row as usize;
                            let id = self.world.id(entities[row]).expect("alive").get();
                            let (at, sprite) = quad_row(row);
                            if sprite.cutoff.is_some() {
                                cut.push((at, sprite, id));
                                return None;
                            }
                            Some((at, sprite, id))
                        }));
                    }
                }
            }
            return;
        }

        // Unindexed or CPU-drawn rows: fill in parallel when large, rolling back if any is cut.
        if count >= 2 * ROWS {
            let mark = draws.mark();
            let mut slots = draws.sprite_slots(count);
            let mut cut_found = 0usize;
            for seg in segs {
                if slots.is_empty() {
                    break;
                }
                let seg_len = (seg.end - seg.start) as usize;
                let take = seg_len.min(slots.len());
                let (seg_slots, rest_slots) = slots.split_at(take);
                slots = rest_slots;
                cut_found += match by {
                    By::Listed => {
                        let rows = &self.listed[seg.start as usize..seg.start as usize + take];
                        fill_sprites_direct_listed(rows, entities, self.world, seg_slots, &quad_row)
                    }
                    By::Roots | By::Children => fill_sprites_direct_range(
                        seg.start as usize,
                        entities,
                        self.world,
                        seg_slots,
                        &quad_row,
                    ),
                };
            }
            if cut_found == 0 {
                return;
            }
            draws.take_back(mark);
        }

        for seg in segs {
            match by {
                By::Listed => {
                    let rows = &self.listed[seg.start as usize..seg.end as usize];
                    draws.extend_sprites(rows.iter().filter_map(|&row| {
                        let row = row as usize;
                        let id = self.world.id(entities[row]).expect("alive").get();
                        let (at, sprite) = quad_row(row);
                        if sprite.cutoff.is_some() {
                            cut.push((at, sprite, id));
                            return None;
                        }
                        Some((at, sprite, id))
                    }));
                }
                By::Roots | By::Children => {
                    draws.extend_sprites((seg.start as usize..seg.end as usize).filter_map(
                        |row| {
                            let id = self.world.id(entities[row]).expect("alive").get();
                            let (at, sprite) = quad_row(row);
                            if sprite.cutoff.is_some() {
                                cut.push((at, sprite, id));
                                return None;
                            }
                            Some((at, sprite, id))
                        },
                    ));
                }
            }
        }
    }

    fn draw_sprites(
        &self,
        items: &[Item],
        seg_range: Range<u32>,
        at_hand: &mut AtHandSlot<SpriteCols<'a>>,
        cut: &mut Vec<(Mat4, Sprite, u64)>,
        draws: &mut Draws,
        shaders: &mut Shaders,
    ) {
        if self.gpu_places && !items.is_empty() {
            let segs = &self.segments[seg_range.start as usize..seg_range.end as usize];
            let all_placed = segs.iter().all(|seg| {
                seg.by == By::Listed
                    && self
                        .indexed
                        .get(seg.table as usize)
                        .is_some_and(|indexed| indexed.on && indexed.all_placed)
            });
            if all_placed {
                draws.set_kept_alpha(self.alpha);
                let first_table = segs[0].table;
                if segs.iter().all(|seg| seg.table == first_table) {
                    let entities = self.tables[first_table as usize].entities();
                    let slots = items.iter().map(|item| {
                        let slot = entities[item.row as usize].slot() as u32;
                        debug_assert!(matches!(
                            self.indexed[first_table as usize].kept[item.row as usize].quad,
                            Quad::Placed(_, kept_slot) if kept_slot == slot
                        ));
                        slot
                    });
                    draws.extend_kept_sprites(shaders, slots);
                } else {
                    let slots = items.iter().map(|item| {
                        let table = self.segments[item.segment as usize].table as usize;
                        let slot = self.tables[table].entities()[item.row as usize].slot() as u32;
                        debug_assert!(matches!(
                            self.indexed[table].kept[item.row as usize].quad,
                            Quad::Placed(_, kept_slot) if kept_slot == slot
                        ));
                        slot
                    });
                    draws.extend_kept_sprites(shaders, slots);
                }
                return;
            }
        }
        let sprite = self.columns.sprite.expect("a table has sprites");
        let columns = |index: u32| {
            let (table, transforms, drawn, tints) = self.placing(index);
            let sprites = table.column::<Sprite>(sprite).expect("it has sprites");
            let flipbooks = Flipbooks::of(self.world, table, self.columns);
            let billboards = billboards_of(table, self.columns.billboard);
            (transforms, sprites, flipbooks, billboards, drawn, tints)
        };
        // An item's matrix and sprite as drawn.
        let quad = |at_hand: &mut AtHandSlot<SpriteCols<'a>>, item: &Item| {
            let (transforms, sprites, flipbooks, billboards, drawn, tints) =
                found(at_hand, item.segment, columns);
            let row = item.row as usize;
            if let Drawn::Kept(kept) = drawn {
                return match kept[row].quad {
                    Quad::Drawn(at, sprite) => (at, sprite),
                    Quad::Placed(..) => unreachable!("the GPU places it"),
                };
            }
            let mut sprite = sprites[row];
            // The flipbook's cell, which a tick would set. A stopped game has had none.
            if let Some(flipbooks) = flipbooks {
                sprite.rect = flipbooks.shown(row, &sprite);
            }
            sprite.color *= self.tinted(tints, drawn, row);
            let at = self.turned(transforms, drawn, item, billboards);
            // Over a map lit by tile, the light where it stands.
            if self.lights.any()
                && let Some(light) = self.lights.at(at.w_axis.truncate().truncate())
            {
                sprite.color *= light.extend(1.0);
            }
            (at, sprite)
        };
        // The slot of an item the GPU places, if it does.
        let placed = |item: &Item| {
            let segment = &self.segments[item.segment as usize];
            let indexed = (self.indexed.get(segment.table as usize))
                .filter(|indexed| indexed.on && segment.by == By::Listed)?;
            match indexed.kept[item.row as usize].quad {
                Quad::Placed(_, slot) => Some(slot),
                Quad::Drawn(..) => None,
            }
        };
        // Stretches the GPU places, by slot, between those drawn here.
        let mut rest = items;
        while !rest.is_empty() {
            let on_gpu = self.gpu_places && placed(&rest[0]).is_some();
            let len = match self.gpu_places {
                true => (rest.iter())
                    .position(|item| placed(item).is_some() != on_gpu)
                    .unwrap_or(rest.len()),
                false => rest.len(),
            };
            let (items, after) = rest.split_at(len);
            rest = after;
            if on_gpu {
                let slots = items.iter().map(|item| placed(item).expect("placed"));
                draws.set_kept_alpha(self.alpha);
                draws.extend_kept_sprites(shaders, slots);
                continue;
            }
            // Many sprites are drawn on the job system's threads, unless one is cut.
            // Past the draws' cap, there are slots for only the first.
            if items.len() >= 2 * ROWS {
                let mark = draws.mark();
                let slots = draws.sprite_slots(items.len());
                let fitting = &items[..slots.len()];
                if fill_sprites(fitting, slots, &quad) == 0 {
                    continue;
                }
                draws.take_back(mark);
            }
            draws.extend_sprites(items.iter().filter_map(|item| {
                let (at, sprite) = quad(at_hand, item);
                if sprite.cutoff.is_some() {
                    cut.push((at, sprite, item.id.get()));
                    return None;
                }
                Some((at, sprite, item.id.get()))
            }));
        }
    }

    fn draw_items(
        &self,
        items: &[Item],
        at_hand: &mut AtHandSlot<LineCols<'a>>,
        looks: &mut Option<Option<&'a ItemLooks>>,
        cut: &mut Vec<(Mat4, Sprite, u64)>,
        line_offsets: &mut Vec<usize>,
        draws: &mut Draws,
    ) {
        let belt = self.columns.belt.expect("a table has lines");
        let looks = looks.get_or_insert_with(|| item_looks(self.world));
        let Some(looks) = *looks else {
            return;
        };
        let columns = |index: u32| {
            let (table, transforms, drawn, tints) = self.placing(index);
            let belts = table.column::<Belt>(belt).expect("it has lines");
            (transforms, belts, drawn, tints)
        };
        let any_cut =
            (looks.sprites.iter()).any(|sprite| sprite.cutoff.is_some() || draws.spreads(sprite));
        #[cfg(test)]
        let sequential = self.lines_sequential;
        #[cfg(not(test))]
        let sequential = false;
        if any_cut || sequential || items.len() < 2 * LINES_CHUNK {
            for item in items {
                let (transforms, belts, drawn, tints) = found(at_hand, item.segment, columns);
                let row = item.row as usize;
                let line = &belts[row];
                let at = self.matrix(transforms, drawn, item);
                if line.is_empty() || at == Mat4::ZERO {
                    continue;
                }
                let tint = self.tinted(tints, drawn, row);
                let quads = line_items(line, looks, at, self.view, tint);
                let id = item.id.get();
                draws.extend_sprites(quads.filter_map(|(at, mut sprite)| {
                    // Over a map lit by tile, the light where it is.
                    if self.lights.any()
                        && let Some(light) = self.lights.at(at.w_axis.truncate().truncate())
                    {
                        sprite.color *= light.extend(1.0);
                    }
                    if sprite.cutoff.is_some() {
                        cut.push((at, sprite, id));
                        return None;
                    }
                    Some((at, sprite, id))
                }));
            }
            return;
        }
        // Pass 1: count each line's visible items on the job system's threads.
        let count_belt = |at_hand: &mut AtHandSlot<LineCols<'a>>, item: &Item| -> usize {
            let (transforms, belts, drawn, _) = found(at_hand, item.segment, columns);
            let line = &belts[item.row as usize];
            if line.is_empty() {
                return 0;
            }
            let at = self.matrix(transforms, drawn, item);
            if at == Mat4::ZERO {
                return 0;
            }
            line_visible_places(line, looks, at, self.view).count()
        };
        line_offsets.resize(items.len() + 1, 0);
        line_offsets[0] = 0;
        count_items_par(items, &mut line_offsets[1..], &count_belt);

        // Sequential in-place exclusive prefix sum over `line_offsets`.
        let mut total = 0usize;
        for slot in &mut line_offsets[1..] {
            total += *slot;
            *slot = total;
        }
        if total == 0 {
            return;
        }

        // Reserve once; past `MAX_DRAWS`, there are slots for only the first items.
        let slots = draws.sprite_slots(total);
        if slots.is_empty() {
            return;
        }

        // Pass 2: fill reserved sprite slots on the job system's threads.
        let fill_belt = |at_hand: &mut AtHandSlot<LineCols<'a>>,
                         item: &Item,
                         slots: &mut SpriteSlots<'_>,
                         written: &mut usize| {
            let (transforms, belts, drawn, tints) = found(at_hand, item.segment, columns);
            let row = item.row as usize;
            let line = &belts[row];
            let at = self.matrix(transforms, drawn, item);
            if line.is_empty() || at == Mat4::ZERO {
                return;
            }
            let tint = self.tinted(tints, drawn, row);
            let id = item.id.get();
            for (quad_at, mut sprite) in line_items(line, looks, at, self.view, tint) {
                if *written == slots.len() {
                    break;
                }
                // Over a map lit by tile, the light where it is.
                if self.lights.any()
                    && let Some(light) = self.lights.at(quad_at.w_axis.truncate().truncate())
                {
                    sprite.color *= light.extend(1.0);
                }
                slots.set(*written, quad_at, &sprite, id);
                *written += 1;
            }
        };
        fill_items_par(items, line_offsets, 0, slots, &fill_belt);
    }

    fn draw_circles(
        &self,
        items: &[Item],
        at_hand: &mut AtHandSlot<CircleCols<'a>>,
        draws: &mut Draws,
        shaders: &mut Shaders,
    ) {
        let circle = self.columns.circle.expect("a table has circles");
        let columns = |index: u32| {
            let (table, transforms, drawn, tints) = self.placing(index);
            let circles = table.column::<Circle>(circle).expect("it has circles");
            (
                transforms,
                circles,
                billboards_of(table, self.columns.billboard),
                drawn,
                tints,
            )
        };
        let circles = items.iter().map(|item| {
            let (transforms, circles, billboards, drawn, tints) =
                found(at_hand, item.segment, columns);
            let row = item.row as usize;
            let mut circle = circles[row];
            circle.color *= self.tinted(tints, drawn, row);
            let at = self.turned(transforms, drawn, item, billboards);
            (at, circle, item.id.get())
        });
        draws.extend_circles(shaders, circles);
    }

    fn draw_texts(
        &self,
        items: &[Item],
        at_hand: &mut AtHandSlot<TextCols<'a>>,
        draws: &mut Draws,
        shaders: &mut Shaders,
        fonts: &mut Fonts,
    ) {
        let text = self.columns.text.expect("a table has texts");
        let columns = |index: u32| {
            let (table, transforms, drawn, tints) = self.placing(index);
            let texts = table.column::<Text>(text).expect("it has texts");
            let effects = self.columns.text_effects;
            (
                transforms,
                texts,
                effects.and_then(|id| table.column::<TextEffects>(id)),
                billboards_of(table, self.columns.billboard),
                drawn,
                tints,
            )
        };
        for item in items {
            let (transforms, texts, effects, billboards, drawn, tints) =
                found(at_hand, item.segment, columns);
            let row = item.row as usize;
            let at = self.turned(transforms, drawn, item, billboards);
            let shown = &texts[row];
            let mut style = shown.style();
            let tint = self.tinted(tints, drawn, row);
            style.color *= tint;
            let mut effects = effects.map(|effects| effects[row]).unwrap_or_default();
            // A tint colors the letters, and fades all of the text.
            effects.outline_color.w *= tint.w;
            effects.shadow_color.w *= tint.w;
            let (text, id) = (&shown.text, item.id.get());
            let glyphs = fonts.lay_out_with(at, text, &style, id, text.len(), &effects);
            draws.extend_glyphs(shaders, glyphs);
        }
    }

    fn draw_meshes(
        &self,
        items: &[Item],
        at_hand: &mut AtHandSlot<MeshCols<'a>>,
        draws: &mut Draws,
        shaders: &mut Shaders,
    ) {
        let mesh = self.columns.mesh.expect("a table has meshes");
        let columns = |index: u32| {
            let (table, transforms, drawn, tints) = self.placing(index);
            let meshes = table.column::<MeshDraw>(mesh).expect("it has meshes");
            let emissives = self
                .columns
                .emissive
                .and_then(|id| table.column::<Emissive>(id));
            (
                table.entities(),
                transforms,
                meshes,
                drawn,
                tints,
                emissives,
            )
        };
        for item in items {
            let (entities, transforms, meshes, drawn, tints, emissives) =
                found(at_hand, item.segment, columns);
            let row = item.row as usize;
            let mut draw = self.skins.draw_of(entities[row], &meshes[row]);
            let at = self.matrix(transforms, drawn, item);
            // As `tinted`, with the row's emissive.
            let shade = match drawn {
                Drawn::Placed(entities) => self.placed.shade(self.world, entities[row]),
                Drawn::Transforms | Drawn::Blended(_) | Drawn::Between(_) | Drawn::Kept(_) => {
                    Shade::NONE.under(
                        tints.map(|tints| &tints[row]),
                        emissives.map(|emissives| &emissives[row]),
                    )
                }
            };
            if shade != Shade::NONE {
                draw = shade.on(&draw, shaders);
            }
            draws.push_draw(at, &draw, item.id.get());
        }
    }

    fn draw_particles(
        &self,
        items: &[Item],
        at_hand: &mut AtHandSlot<EmitterCols<'a>>,
        emitters: &mut Emitters,
        clock: Clock,
        draws: &mut Draws,
    ) {
        let emitter = self.columns.emitter.expect("a table has emitters");
        let columns = |index: u32| {
            let (table, transforms, drawn, _) = self.placing(index);
            let emitters = table.column::<ParticleEmitter>(emitter);
            (transforms, emitters.expect("it has emitters"), drawn)
        };
        for item in items {
            let (transforms, emitted, drawn) = found(at_hand, item.segment, columns);
            let row = item.row as usize;
            // Where it draws, even hidden, so its bursts are born where it is.
            let at = self.shifted(item, self.unshifted(transforms, drawn, item));
            // Where the latest tick left the emitter. Its bursts are born there.
            let ticked = self.shifted(
                item,
                match drawn {
                    Drawn::Placed(entities) => {
                        let place = self.placed.kept(self.world, entities[row]);
                        from_origin(place.expect("a drawn entity is placed").matrix, self.origin)
                    }
                    Drawn::Transforms | Drawn::Blended(_) | Drawn::Between(_) | Drawn::Kept(_) => {
                        transforms[row].matrix_from(self.origin)
                    }
                },
            );
            let particles = emitters.emit(item.id, &emitted[row], at, ticked, clock);
            if !self.hidden(item) {
                draws.push_particles(particles);
            }
        }
    }
}

/// The sprites of `entity`'s children that stand on its tile world ([`Stands`]), as `placed` has
/// them draw this frame, but those `fogs` hide.
fn standing_on<'w>(
    world: &'w World,
    placed: &'w Placements,
    fogs: &'w Fogs,
    entity: Entity,
) -> impl Iterator<Item = Standing> + 'w {
    let children = (world.component::<Stands>().is_some())
        .then(|| world.children(entity).ok())
        .flatten();
    children.into_iter().flatten().filter_map(move |child| {
        world.get::<Stands>(child)?;
        let mut sprite = *world.get::<Sprite>(child)?;
        if fogs.any_hidden() && fogs.hides(child) {
            return None;
        }
        let place = placed.drawn(world, child)?.matrix;
        sprite.color *= placed.shade(world, child).tint;
        let id = world.id(child)?.get();
        let peeks = world.get::<Peeks>(child).is_some();
        // A baked sheet's cell stands by its pivot, lit by the sheet's maps unless it names its
        // own.
        let described = sprite
            .texture
            .and_then(|texture| world.assets().sheet(texture));
        let cell = described.map_or(Mat4::IDENTITY, |described| {
            sprite.normal_map = sprite.normal_map.or(described.normal);
            sprite.surface_map = sprite.surface_map.or(described.surface);
            described.cells.standing()
        });
        Some(Standing {
            place,
            sprite,
            id,
            peeks,
            cell,
        })
    })
}

/// The components drawing reads, where the world has them.
#[derive(Clone, Copy)]
struct Columns {
    tile_map: Option<ComponentId>,
    tile_world: Option<ComponentId>,
    sand: Option<ComponentId>,
    sprite: Option<ComponentId>,
    flipbook: Option<ComponentId>,
    sheet_clip: Option<ComponentId>,
    belt: Option<ComponentId>,
    circle: Option<ComponentId>,
    text: Option<ComponentId>,
    text_effects: Option<ComponentId>,
    mesh: Option<ComponentId>,
    emitter: Option<ComponentId>,
    parent: Option<ComponentId>,
    tint: Option<ComponentId>,
    emissive: Option<ComponentId>,
    billboard: Option<ComponentId>,
    parallax: Option<ComponentId>,
    motor_juice: Option<ComponentId>,
    /// Sprites that tile worlds draw ([`Stands`]), not the sprite pass.
    stands: Option<ComponentId>,
}

impl Columns {
    fn of(world: &World) -> Self {
        Self {
            tile_map: world.component::<TileMap>(),
            tile_world: world.component::<TileWorld>(),
            sand: world.component::<Sand>(),
            sprite: world.component::<Sprite>(),
            flipbook: world.component::<Flipbook>(),
            sheet_clip: world.component::<SheetClip>(),
            belt: world.component::<Belt>(),
            circle: world.component::<Circle>(),
            text: world.component::<Text>(),
            text_effects: world.component::<TextEffects>(),
            mesh: world.component::<MeshDraw>(),
            emitter: world.component::<ParticleEmitter>(),
            parent: world.component::<Parent>(),
            tint: world.component::<Tint>(),
            emissive: world.component::<Emissive>(),
            billboard: world.component::<Billboard>(),
            parallax: world.component::<Parallax>(),
            motor_juice: world.component::<MotorJuice>(),
            stands: world.component::<Stands>(),
        }
    }
}

/// Each visible item of `line` (its steps from start and sprite in `looks`) for a line drawn at
/// `at` under `view`.
///
/// Shared by counting and filling so both evaluate identical visibility tests. A line none of
/// whose items the view could see costs two points' tests, not its items'.
fn line_visible_places<'a>(
    line: &'a Belt,
    looks: &'a crate::ItemLooks,
    at: Mat4,
    view: Option<[Vec2; 2]>,
) -> impl Iterator<Item = (u32, &'a Sprite)> + 'a {
    let size = looks.size;
    let along = at.x_axis.truncate().truncate();
    let start = at.w_axis.truncate().truncate();
    // How far an item's quad reaches from its middle, in each axis of the view.
    let reach = (along.abs() + at.y_axis.truncate().truncate().abs()) * (size / 2.0);
    let unit = 1.0 / BELT_STEPS as f32;
    let end = start + along * (line.length as f32 * unit);
    let seen = move |least: Vec2, most: Vec2| match view {
        None => true,
        Some([low, high]) => least.cmple(high + reach).all() && most.cmpge(low - reach).all(),
    };
    let any = seen(start.min(end), start.max(end));
    let places = any.then(|| line.places()).into_iter().flatten();
    places.filter_map(move |(steps, kind)| {
        let middle = start + along * (steps as f32 * unit);
        if !seen(middle, middle) {
            return None;
        }
        let sprite = looks.sprites.get(kind as usize)?;
        Some((steps, sprite))
    })
}

/// The matrices and sprites of `line`'s items that `view` sees, or all of them without a view, for
/// a line drawn at `at`, tinted by `tint`.
///
/// Items draw where the latest tick left them, along their line's +X, `looks`' size square.
fn line_items<'a>(
    line: &'a Belt,
    looks: &'a crate::ItemLooks,
    at: Mat4,
    view: Option<[Vec2; 2]>,
    tint: Vec4,
) -> impl Iterator<Item = (Mat4, Sprite)> + 'a {
    let unit = 1.0 / BELT_STEPS as f32;
    let scale = Mat4::from_scale(Vec3::new(looks.size, looks.size, 1.0));
    let scaled = at * scale;
    line_visible_places(line, looks, at, view).map(move |(steps, sprite)| {
        let mut sprite = *sprite;
        sprite.color *= tint;
        let mut matrix = scaled;
        matrix.w_axis = at * Vec4::new(steps as f32 * unit, 0.0, 0.0, 1.0);
        (matrix, sprite)
    })
}

/// What a segment's rows draw by: transforms, roots' matrices blended between ticks (starting at
/// the first row's), roots blended as drawn from what they draw from, where children are placed,
/// or an indexed table's kept quads, by row.
#[derive(Clone, Copy)]
enum Drawn<'a> {
    Transforms,
    Blended(&'a [Mat4]),
    Between(&'a [Transform]),
    Placed(&'a [Entity]),
    Kept(&'a [Kept]),
}

/// How many rows a job blends.
const CHUNK: usize = 1024;

/// Writes into `out` each row's matrix from `origin`, `alpha` of the way from `from` to `to`.
///
/// Splits rows in two at a multiple of [`CHUNK`], for two jobs, until runs are a chunk or less.
fn blend(out: &mut [Mat4], from: &[Transform], to: &[Transform], (alpha, origin): (f32, DVec3)) {
    let len = out.len();
    if len <= CHUNK {
        // A shorter run can take less than the 10 µs or so a zone is for.
        let _zone = (len == CHUNK).then(|| gg_core::zone!("blend"));
        for ((out, from), to) in out.iter_mut().zip(from).zip(to) {
            *out = interpolation::between(from, to, alpha).matrix_from(origin);
        }
        return;
    }
    let mid = len.div_ceil(CHUNK) / 2 * CHUNK;
    let (a, b) = out.split_at_mut(mid);
    let ((from_a, from_b), (to_a, to_b)) = (from.split_at(mid), to.split_at(mid));
    jobs::join(
        || blend(a, from_a, to_a, (alpha, origin)),
        || blend(b, from_b, to_b, (alpha, origin)),
    );
}

/// A table's billboards, if it has them.
fn billboards_of(table: &Table, billboard: Option<ComponentId>) -> Option<&[Billboard]> {
    billboard.and_then(|id| table.column::<Billboard>(id))
}

/// A table's flipbooks, and the world's assets if its rows play them by a [`SheetClip`].
#[derive(Clone, Copy)]
struct Flipbooks<'a> {
    books: &'a [Flipbook],
    sheets: Option<&'a Assets>,
}

impl<'a> Flipbooks<'a> {
    /// `table`'s, a table of `world`, if it has them.
    fn of(world: &'a World, table: &'a Table, columns: Columns) -> Option<Self> {
        let clips = columns.sheet_clip.is_some_and(|id| table.has(id));
        Some(Self {
            books: table.column::<Flipbook>(columns.flipbook?)?,
            sheets: clips.then(|| world.assets()),
        })
    }

    /// The part of its sheet row `row`'s flipbook shows on `sprite`.
    #[inline]
    fn shown(&self, row: usize, sprite: &Sprite) -> [Vec2; 2] {
        animation::shown(&self.books[row], sprite, self.sheets)
    }
}

/// Adds to `segments` the runs of consecutive `rows` of `table` at one `z`, of `kind`.
fn cut(
    segments: &mut Vec<Segment>,
    rows: impl Iterator<Item = usize>,
    z: impl Fn(usize) -> f64,
    kind: Kind,
    table: u32,
    by: By,
) {
    let mut push = |rows: Range<usize>, z: f64| {
        let order = segments.len() as u32;
        segments.push(Segment {
            z,
            order,
            kind,
            table,
            start: rows.start as u32,
            end: rows.end as u32,
            by,
            repeat: Vec2::ZERO,
        });
    };
    // The run so far, and its z.
    let mut run: Option<(Range<usize>, f64)> = None;
    for row in rows {
        let at = depth(z(row));
        match &mut run {
            Some((rows, z)) if rows.end == row && z.total_cmp(&at).is_eq() => rows.end += 1,
            _ => {
                if let Some((rows, z)) = run.replace((row..row + 1, at)) {
                    push(rows, z);
                }
            }
        }
    }
    if let Some((rows, z)) = run {
        push(rows, z);
    }
}

/// How many lines a job counts or fills.
const LINES_CHUNK: usize = 64;

/// Counts each line's visible items into `counts`, splitting in two for two jobs until runs are
/// [`LINES_CHUNK`] or fewer.
fn count_items_par<T: Copy>(
    items: &[Item],
    counts: &mut [usize],
    count: &(impl Fn(&mut [Option<(u32, T)>; AT_HAND], &Item) -> usize + Sync),
) {
    debug_assert_eq!(items.len(), counts.len());
    if items.len() <= LINES_CHUNK {
        let _zone = (items.len() == LINES_CHUNK).then(|| gg_core::zone!("count lines"));
        let mut at_hand = [None; AT_HAND];
        for (item, out) in items.iter().zip(counts.iter_mut()) {
            *out = count(&mut at_hand, item);
        }
        return;
    }
    let mid = items.len() / 2;
    let (items_a, items_b) = items.split_at(mid);
    let (counts_a, counts_b) = counts.split_at_mut(mid);
    jobs::join(
        || count_items_par(items_a, counts_a, count),
        || count_items_par(items_b, counts_b, count),
    );
}

/// Fills `slots` with `items`' visible quads starting at global offset `base`, where `offsets`
/// has `items.len() + 1` exclusive prefix sums (`offsets[0] == base`).
///
/// Splits in two for two jobs until runs are [`LINES_CHUNK`] or fewer. Stops cleanly when `slots`
/// holds fewer than `offsets[items.len()] - base` (past `MAX_DRAWS`).
fn fill_items_par<T: Copy>(
    items: &[Item],
    offsets: &[usize],
    base: usize,
    mut slots: SpriteSlots<'_>,
    fill: &(impl Fn(&mut [Option<(u32, T)>; AT_HAND], &Item, &mut SpriteSlots<'_>, &mut usize) + Sync),
) {
    debug_assert_eq!(offsets.len(), items.len() + 1);
    debug_assert_eq!(offsets[0], base);
    if slots.is_empty() {
        return;
    }
    if items.len() <= LINES_CHUNK {
        let _zone = (items.len() == LINES_CHUNK).then(|| gg_core::zone!("line items"));
        let mut at_hand = [None; AT_HAND];
        let mut written = 0;
        for (i, item) in items.iter().enumerate() {
            if offsets[i + 1] == offsets[i] {
                continue;
            }
            fill(&mut at_hand, item, &mut slots, &mut written);
            if written == slots.len() {
                break;
            }
        }
        debug_assert_eq!(written, slots.len());
        return;
    }
    let mid = items.len() / 2;
    let left_fit = (offsets[mid] - base).min(slots.len());
    let (slots_a, slots_b) = slots.split_at(left_fit);
    let (items_a, items_b) = items.split_at(mid);
    let offsets_a = &offsets[..=mid];
    let offsets_b = &offsets[mid..];
    if slots_a.is_empty() {
        fill_items_par(items_b, offsets_b, offsets[mid], slots_b, fill);
    } else if slots_b.is_empty() {
        fill_items_par(items_a, offsets_a, base, slots_a, fill);
    } else {
        jobs::join(
            || fill_items_par(items_a, offsets_a, base, slots_a, fill),
            || fill_items_par(items_b, offsets_b, offsets[mid], slots_b, fill),
        );
    }
}

/// Fills `slots` with `items`' quads as `quad` gives them, and returns how many don't draw so: the
/// cut, and those that show several cells of a trimmed sheet, whose slots don't hold them.
///
/// Splits items in two at a multiple of [`ROWS`], for two jobs, until runs are that many or fewer.
/// Each job keeps its own columns at hand.
fn fill_sprites<T: Copy>(
    items: &[Item],
    mut slots: SpriteSlots<'_>,
    quad: &(impl Fn(&mut [Option<(u32, T)>; AT_HAND], &Item) -> (Mat4, Sprite) + Sync),
) -> usize {
    let len = items.len();
    if len <= ROWS {
        let _zone = (len == ROWS).then(|| gg_core::zone!("sprites"));
        let mut at_hand = [None; AT_HAND];
        let mut cut = 0;
        for (slot, item) in items.iter().enumerate() {
            let (at, sprite) = quad(&mut at_hand, item);
            let set = sprite.cutoff.is_none() && slots.set(slot, at, &sprite, item.id.get());
            cut += usize::from(!set);
        }
        return cut;
    }
    let mid = len.div_ceil(ROWS) / 2 * ROWS;
    let (slots_a, slots_b) = slots.split_at(mid);
    let (items_a, items_b) = items.split_at(mid);
    let (a, b) = jobs::join(
        || fill_sprites(items_a, slots_a, quad),
        || fill_sprites(items_b, slots_b, quad),
    );
    a + b
}

/// Fills `slots` with consecutive rows `start..start + slots.len()` of one table, returning how
/// many don't draw so, as [`fill_sprites`] does.
fn fill_sprites_direct_range(
    start: usize,
    entities: &[Entity],
    world: &World,
    mut slots: SpriteSlots<'_>,
    quad: &(impl Fn(usize) -> (Mat4, Sprite) + Sync),
) -> usize {
    let len = slots.len();
    if len <= ROWS {
        let _zone = (len == ROWS).then(|| gg_core::zone!("sprites"));
        let mut cut = 0;
        for offset in 0..len {
            let row = start + offset;
            let (at, sprite) = quad(row);
            let id = world.id(entities[row]).expect("alive").get();
            let set = sprite.cutoff.is_none() && slots.set(offset, at, &sprite, id);
            cut += usize::from(!set);
        }
        return cut;
    }
    let mid = len.div_ceil(ROWS) / 2 * ROWS;
    let (slots_a, slots_b) = slots.split_at(mid);
    let (a, b) = jobs::join(
        || fill_sprites_direct_range(start, entities, world, slots_a, quad),
        || fill_sprites_direct_range(start + mid, entities, world, slots_b, quad),
    );
    a + b
}

/// Fills `slots` with `rows` of one table, returning how many don't draw so, as [`fill_sprites`]
/// does.
fn fill_sprites_direct_listed(
    rows: &[u32],
    entities: &[Entity],
    world: &World,
    mut slots: SpriteSlots<'_>,
    quad: &(impl Fn(usize) -> (Mat4, Sprite) + Sync),
) -> usize {
    debug_assert_eq!(rows.len(), slots.len());
    let len = rows.len();
    if len <= ROWS {
        let _zone = (len == ROWS).then(|| gg_core::zone!("sprites"));
        let mut cut = 0;
        for (slot, &row) in rows.iter().enumerate() {
            let row = row as usize;
            let (at, sprite) = quad(row);
            let id = world.id(entities[row]).expect("alive").get();
            let set = sprite.cutoff.is_none() && slots.set(slot, at, &sprite, id);
            cut += usize::from(!set);
        }
        return cut;
    }
    let mid = len.div_ceil(ROWS) / 2 * ROWS;
    let (slots_a, slots_b) = slots.split_at(mid);
    let (rows_a, rows_b) = rows.split_at(mid);
    let (a, b) = jobs::join(
        || fill_sprites_direct_listed(rows_a, entities, world, slots_a, quad),
        || fill_sprites_direct_listed(rows_b, entities, world, slots_b, quad),
    );
    a + b
}

/// Runs `keep` on each of `rows`, ascending, with its kept quad: `kept` holds row `base`'s on.
///
/// Splits rows in two, and `kept` at the second half's first row, for two jobs, until runs are
/// [`ROWS`] or fewer.
fn keep_quads(
    kept: &mut [Kept],
    base: usize,
    rows: &[u32],
    keep: &(impl Fn(usize, &mut Kept) + Sync),
) {
    if rows.len() <= ROWS {
        for &row in rows {
            let row = row as usize;
            keep(row, &mut kept[row - base]);
        }
        return;
    }
    let mid = rows.len() / 2;
    let split = rows[mid] as usize;
    let (kept_a, kept_b) = kept.split_at_mut(split - base);
    jobs::join(
        || keep_quads(kept_a, base, &rows[..mid], keep),
        || keep_quads(kept_b, split, &rows[mid..], keep),
    );
}

/// Returns `z` as drawing orders by it.
///
/// -0.0 becomes 0.0, so both are one depth. Every other z stays bit for bit, and `total_cmp` orders
/// those the same on every machine. It compares with 0.0 instead of adding 0.0, because adding
/// would leave a NaN's bits to the platform.
fn depth(z: f64) -> f64 {
    if z == 0.0 { 0.0 } else { z }
}

/// Below this length, comparison sort beats radix sort's histogram setup.
const RADIX_THRESHOLD: usize = 64;

/// Maps `z` to a `u64` whose unsigned order matches [`f64::total_cmp`] across every finite value,
/// signed zero, infinity and NaN payload.
#[inline]
fn sortable_f64(z: f64) -> u64 {
    let bits = z.to_bits();
    let mask = ((bits as i64) >> 63) as u64 | (1u64 << 63);
    bits ^ mask
}

/// Sorts `segments` by `(z.total_cmp, kind, order)` using zero-allocation LSD radix sort.
///
/// Assumes `segments` arrives in ascending `order` (as [`cut()`] emits it), which LSD stability
/// preserves across equal `(z, kind)` keys.
fn radix_sort_segments(segments: &mut [Segment], buf: &mut Vec<Segment>) {
    let len = segments.len();
    if len < RADIX_THRESHOLD {
        segments.sort_unstable_by(|a, b| {
            let z = a.z.total_cmp(&b.z);
            z.then(a.kind.cmp(&b.kind)).then(a.order.cmp(&b.order))
        });
        return;
    }
    debug_assert!(segments.windows(2).all(|w| w[0].order < w[1].order));

    let mut kind_counts = [0usize; 16];
    let mut z_counts = [[0usize; 256]; 8];
    let mut already_sorted = true;
    let first = &segments[0];
    let mut prev_z = sortable_f64(first.z);
    let mut prev_kind = first.kind as usize;
    kind_counts[prev_kind] += 1;
    for (pass, hist) in z_counts.iter_mut().enumerate() {
        hist[((prev_z >> (pass * 8)) & 0xff) as usize] += 1;
    }
    for seg in &segments[1..] {
        let z = sortable_f64(seg.z);
        let k = seg.kind as usize;
        if z < prev_z || (z == prev_z && k < prev_kind) {
            already_sorted = false;
        }
        prev_z = z;
        prev_kind = k;
        kind_counts[k] += 1;
        for (pass, hist) in z_counts.iter_mut().enumerate() {
            hist[((z >> (pass * 8)) & 0xff) as usize] += 1;
        }
    }
    if already_sorted {
        return;
    }

    if buf.len() < len {
        buf.resize(len, segments[0]);
    }
    let tmp = &mut buf[..len];
    let mut in_tmp = false;

    if kind_counts[segments[0].kind as usize] != len {
        let mut offsets = [0usize; 16];
        let mut sum = 0;
        for (offset, &count) in offsets.iter_mut().zip(&kind_counts) {
            *offset = sum;
            sum += count;
        }
        for &seg in segments.iter() {
            let b = seg.kind as usize;
            tmp[offsets[b]] = seg;
            offsets[b] += 1;
        }
        in_tmp = true;
    }

    for (pass, hist) in z_counts.iter().enumerate() {
        let shift = pass * 8;
        let sample = ((prev_z >> shift) & 0xff) as usize;
        if hist[sample] == len {
            continue;
        }
        let mut offsets = [0usize; 256];
        let mut sum = 0;
        for (offset, &count) in offsets.iter_mut().zip(hist) {
            *offset = sum;
            sum += count;
        }
        if in_tmp {
            for &seg in tmp.iter() {
                let b = ((sortable_f64(seg.z) >> shift) & 0xff) as usize;
                segments[offsets[b]] = seg;
                offsets[b] += 1;
            }
        } else {
            for &seg in segments.iter() {
                let b = ((sortable_f64(seg.z) >> shift) & 0xff) as usize;
                tmp[offsets[b]] = seg;
                offsets[b] += 1;
            }
        }
        in_tmp = !in_tmp;
    }

    if in_tmp {
        segments.copy_from_slice(tmp);
    }
}

/// Sorts `items` by `item.id.get()`, those of one ID by their segments, using zero-allocation LSD
/// radix sort. They come in their segments' order.
fn radix_sort_items(items: &mut [Item], buf: &mut Vec<Item>) {
    let len = items.len();
    if len < RADIX_THRESHOLD {
        items.sort_unstable_by_key(|item| (item.id, item.segment));
        return;
    }
    let mut counts = [[0usize; 256]; 8];
    let mut already_sorted = true;
    let mut prev = items[0].id.get();
    for (pass, hist) in counts.iter_mut().enumerate() {
        hist[((prev >> (pass * 8)) & 0xff) as usize] += 1;
    }
    for item in &items[1..] {
        let key = item.id.get();
        if key < prev {
            already_sorted = false;
        }
        prev = key;
        for (pass, hist) in counts.iter_mut().enumerate() {
            hist[((key >> (pass * 8)) & 0xff) as usize] += 1;
        }
    }
    if already_sorted {
        return;
    }

    if buf.len() < len {
        buf.resize(len, items[0]);
    }
    let tmp = &mut buf[..len];
    let mut in_tmp = false;

    for (pass, hist) in counts.iter().enumerate() {
        let shift = pass * 8;
        let sample = ((prev >> shift) & 0xff) as usize;
        if hist[sample] == len {
            continue;
        }
        let mut offsets = [0usize; 256];
        let mut sum = 0;
        for (offset, &count) in offsets.iter_mut().zip(hist) {
            *offset = sum;
            sum += count;
        }
        if in_tmp {
            for &item in tmp.iter() {
                let b = ((item.id.get() >> shift) & 0xff) as usize;
                items[offsets[b]] = item;
                offsets[b] += 1;
            }
        } else {
            for &item in items.iter() {
                let b = ((item.id.get() >> shift) & 0xff) as usize;
                tmp[offsets[b]] = item;
                offsets[b] += 1;
            }
        }
        in_tmp = !in_tmp;
    }

    if in_tmp {
        items.copy_from_slice(tmp);
    }
}

/// Puts the sorted `segments`' rows into `items` and `groups`: a group per z and kind, each in ID
/// order.
///
/// Single-table groups whose table is [`Table::is_id_sorted`] skip sorting; sprite groups emit
/// [`GroupSource::Direct`] and skip writing `items`.
fn sort(
    world: &World,
    segments: &[Segment],
    listed: &[u32],
    items: &mut Vec<Item>,
    item_buf: &mut Vec<Item>,
    groups: &mut Vec<Group>,
) {
    items.clear();
    groups.clear();
    let tables = world.tables();
    let mut first = 0u32;
    let same = |a: &Segment, b: &Segment| a.kind == b.kind && a.z.total_cmp(&b.z).is_eq();
    for group in segments.chunk_by(same) {
        let seg_end = first + group.len() as u32;
        let kind = group[0].kind;
        let table_idx = group[0].table;
        let table = &tables[table_idx as usize];
        let whole = |seg: &Segment| seg.table == table_idx && seg.repeat == Vec2::ZERO;
        let single_sorted_table = table.is_id_sorted() && group.iter().all(whole);

        if single_sorted_table && kind == Kind::Sprite {
            let count: u32 = group.iter().map(|seg| seg.end - seg.start).sum();
            debug_assert!({
                let entities = table.entities();
                let mut prev = 0u64;
                group.iter().all(|seg| {
                    seg.rows().all(|at| {
                        let row = match seg.by {
                            By::Listed => listed[at as usize],
                            By::Roots | By::Children => at,
                        };
                        let id = world.id(entities[row as usize]).expect("alive").get();
                        let ok = id > prev;
                        prev = id;
                        ok
                    })
                })
            });
            groups.push(Group {
                kind,
                segments: first..seg_end,
                source: GroupSource::Direct { count },
            });
            first = seg_end;
            continue;
        }

        let start = items.len();
        for (index, segment) in (first..).zip(group) {
            let entities = tables[segment.table as usize].entities();
            let row = |at: u32| match segment.by {
                By::Listed => listed[at as usize],
                By::Roots | By::Children => at,
            };
            for row in segment.rows().map(row) {
                let id = world.id(entities[row as usize]);
                let id = id.expect("a table's rows are alive");
                items.push(Item {
                    id,
                    segment: index,
                    row,
                });
            }
        }
        if single_sorted_table {
            debug_assert!(items[start..].is_sorted_by_key(|item| item.id));
        } else {
            // IDs are unique, except a row's repeats, which stay in their segments' order.
            radix_sort_items(&mut items[start..], item_buf);
        }
        let end = u32::try_from(items.len()).expect("fewer than 2^32 rows drawn");
        groups.push(Group {
            kind,
            segments: first..seg_end,
            source: GroupSource::Items(start as u32..end),
        });
        first = seg_end;
    }
}

/// How many segments' columns drawing keeps at hand. Each segment index picks a slot.
///
/// A group's segments have consecutive indices. So a group of this many segments or fewer finds
/// each segment's columns once, even though its rows interleave in ID order.
const AT_HAND: usize = 16;

/// The columns for segment `index`: those `at` keeps for it, else what `find` gives, kept in the
/// index's slot.
// Asked to be inlined because it's called for each item drawn. Left to LLVM, inlining depends on
// how the crate splits into codegen units, and a frame of the swarm's 100,000 sprites shows the
// calls.
#[inline]
fn found<T: Copy>(
    at: &mut [Option<(u32, T)>; AT_HAND],
    index: u32,
    find: impl FnOnce(u32) -> T,
) -> T {
    let at = &mut at[index as usize % AT_HAND];
    match *at {
        Some((segment, columns)) if segment == index => columns,
        _ => at.insert((index, find(index))).1,
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_3, FRAC_PI_4};
    use std::iter;
    use std::path::Path;

    use gg_world::sheet::{Described, SheetCells};

    use gg_core::math::{Quat, Vec2, Vec3, Vec4};
    use gg_renderer::{
        AlphaMode, Blend, CutBefore, Mesh, Meshes, Mipmaps, Shader, Shaders, Textures,
    };

    use super::*;
    use crate::testing::model_draw;
    use crate::{Component, Emissive, Entity, Tint};

    #[derive(Clone, Copy, Component)]
    struct Marked;

    /// Keep the sign of zero in transforms. Draws compares sprite parameters as bytes already.
    #[track_caller]
    pub(super) fn assert_same_draws(a: &Draws, b: &Draws, case: std::fmt::Arguments<'_>) {
        fn bits(draws: &Draws) -> &[u32] {
            bytemuck::cast_slice(draws.transforms())
        }
        assert_eq!(a.len(), b.len(), "{case}: draw count");
        if bits(a) != bits(b) {
            let draw = a
                .transforms()
                .iter()
                .zip(b.transforms())
                .position(|(x, y)| bytemuck::bytes_of(x) != bytemuck::bytes_of(y))
                .expect("different transform");
            panic!(
                "{case}: transform {draw}: {:?} vs {:?}",
                a.transforms()[draw],
                b.transforms()[draw]
            );
        }
        assert!(a == b, "{case}: draw lists differ");
    }

    fn sprite_of(draws: &mut Draws, matrix: Mat4, sprite: Sprite, id: EntityId) {
        draws.extend_sprites(iter::once((matrix, sprite, id.get())));
    }

    /// Where a scratch's buffers are and how big.
    fn held(scratch: &Scratch) -> [(usize, usize); 16] {
        let Scratch {
            segments,
            segment_buf,
            last,
            blended,
            blends,
            items,
            item_buf,
            groups,
            sorted: _,
            blending,
            meshes_seen: _,
            materials: _,
            checked_by: _,
            warned: _,
            emitters: _,
            shifts: _,
            fogs: _,
            facing: _,
            view: _,
            lights: _,
            squashes: _,
            cut,
            cut_history,
            jumps: _,
            skins: _,
            sand: _,
            chunks: _,
            lines: _,
            line_offsets,
            lines_unindexed: _,
            lines_sequential: _,
            kept_sprites: _,
            quads_drawn: _,
            map: _,
            tile_worlds: _,
            listed,
            last_listed,
            culled: _,
            mapped: _,
            hides_texts: _,
        } = scratch;
        let [history_last, history_now, befores] = cut_history.held();
        [
            (segments.as_ptr().addr(), segments.capacity()),
            (segment_buf.as_ptr().addr(), segment_buf.capacity()),
            (last.as_ptr().addr(), last.capacity()),
            (blended.as_ptr().addr(), blended.capacity()),
            (blends.as_ptr().addr(), blends.capacity()),
            (items.as_ptr().addr(), items.capacity()),
            (item_buf.as_ptr().addr(), item_buf.capacity()),
            (groups.as_ptr().addr(), groups.capacity()),
            (blending.as_ptr().addr(), blending.capacity()),
            (cut.as_ptr().addr(), cut.capacity()),
            history_last,
            history_now,
            befores,
            (line_offsets.as_ptr().addr(), line_offsets.capacity()),
            (listed.as_ptr().addr(), listed.capacity()),
            (last_listed.as_ptr().addr(), last_listed.capacity()),
        ]
    }

    fn flat_color(shaders: &mut Shaders, blend: Blend) -> Shader<[f32; 3], Vec4> {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/flat_color.slang");
        let flat = shaders.add::<[f32; 3], Vec4>("flat color", &fixture, blend);
        flat.expect("the shader compiles")
    }

    fn add_triangle(meshes: &mut Meshes) -> Mesh<[f32; 3]> {
        let corners = [[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.0, 0.5, 0.0]];
        let triangle = meshes.add("triangle", &corners, &[0, 1, 2]);
        triangle.expect("a mesh")
    }

    /// A triangle and a blending color shader of `shaders`: a mesh that draws back to front by z,
    /// like sprites. A world's draw draws only through the shaders it's drawn with.
    fn flat_triangle(shaders: &mut Shaders) -> (Mesh<[f32; 3]>, Shader<[f32; 3], Vec4>) {
        let flat = flat_color(shaders, Blend::Alpha);
        (add_triangle(&mut Meshes::default()), flat)
    }

    enum Expected {
        Sprite(Entity, Transform, Sprite),
        Mesh(Entity, Transform, MeshDraw),
    }

    /// Sprites and meshes at several z's across tables draw back to front.
    ///
    /// At one z, sprites draw under meshes, each in ID order at any table. Two tables' rows
    /// alternate between two z's, so dozens of runs share each z. That is enough for an order by
    /// table or row to show.
    #[test]
    fn the_world_draws_back_to_front_by_z() {
        let mut shaders = Shaders::default();
        let (triangle, flat) = flat_triangle(&mut shaders);
        // Each draw is told apart by its x and its color.
        let mut next = 0.0;
        let mut new = |z: f32| {
            next += 1.0;
            let at = Transform {
                translation: Vec3::new(next, 0.0, z).as_dvec3(),
                ..Transform::IDENTITY
            };
            let sprite = Sprite {
                color: Vec4::splat(next),
                ..Sprite::default()
            };
            (at, sprite, MeshDraw::new(triangle, flat, Vec4::splat(next)))
        };
        let mut world = World::default();
        let mut expected = Vec::new();
        let alternating = |row: usize| if row.is_multiple_of(2) { 0.5 } else { 0.6 };
        for z in [0.3, 0.1, 0.1].into_iter().chain((0..20).map(alternating)) {
            let (at, sprite, _) = new(z);
            let entity = world.spawn((at, sprite));
            expected.push(Expected::Sprite(entity, at, sprite));
        }
        for z in (0..20).map(alternating).chain([0.1]) {
            let (at, sprite, _) = new(z);
            let entity = world.spawn((Marked, sprite, at));
            expected.push(Expected::Sprite(entity, at, sprite));
        }
        for z in [0.2, 0.1] {
            let (at, _, mesh) = new(z);
            let entity = world.spawn((at, mesh));
            expected.push(Expected::Mesh(entity, at, mesh));
        }
        for z in [0.2, 0.0, 0.1] {
            let (at, sprite, mesh) = new(z);
            let entity = world.spawn((at, sprite, mesh));
            expected.push(Expected::Sprite(entity, at, sprite));
            expected.push(Expected::Mesh(entity, at, mesh));
        }
        // Nothing to draw, or nowhere to draw it.
        let (at, sprite, _) = new(0.0);
        world.spawn(at);
        world.spawn(sprite);

        // Back to front; at one z, sprites under meshes, each by ID.
        let key = |expected: &Expected| match expected {
            Expected::Sprite(entity, at, _) => (at.translation.z, 0, world.id(*entity)),
            Expected::Mesh(entity, at, _) => (at.translation.z, 1, world.id(*entity)),
        };
        expected.sort_by(|a, b| {
            let (a, b) = (key(a), key(b));
            a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2))
        });
        let mut want = Draws::default();
        want.draw_scene();
        let id = |entity: &Entity| world.id(*entity).expect("alive");
        for expected in &expected {
            match expected {
                Expected::Sprite(entity, at, sprite) => {
                    sprite_of(&mut want, at.matrix_from(DVec3::ZERO), *sprite, id(entity));
                }
                Expected::Mesh(entity, at, mesh) => {
                    want.push_draw(at.matrix_from(DVec3::ZERO), mesh, id(entity).get());
                }
            }
        }
        let mut draws = Draws::default();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut shaders,
            &mut Fonts::new(&mut Textures::default()),
            &mut Scratch::default(),
        );
        assert_eq!(draws, want);
    }

    /// Sprites and blending meshes at 0.0 and -0.0 draw as one z: sprites under meshes, each in ID
    /// order. A sign-only change changes nothing, in a kept scratch too.
    #[test]
    fn both_zeros_are_one_z() {
        let mut shaders = Shaders::default();
        let (triangle, flat) = flat_triangle(&mut shaders);
        let mut world = World::default();
        let (mut sprites, mut meshes) = (Vec::new(), Vec::new());
        // Each told apart by its x and its color.
        for (i, z) in [0.0, -0.0, -0.0, 0.0, -0.0, 0.0].into_iter().enumerate() {
            let n = i as f32;
            let at = at_x(n, z);
            let sprite = Sprite {
                color: Vec4::splat(n),
                ..Sprite::default()
            };
            sprites.push((world.spawn((at, sprite)), at, sprite));
            let mesh = MeshDraw::new(triangle, flat, Vec4::splat(n));
            meshes.push((world.spawn((at, mesh)), at, mesh));
        }
        sprites.sort_by_key(|&(entity, ..)| world.id(entity));
        meshes.sort_by_key(|&(entity, ..)| world.id(entity));
        let mut want = Draws::default();
        want.draw_scene();
        let id = |entity: Entity| world.id(entity).expect("alive");
        for &(entity, at, sprite) in &sprites {
            sprite_of(&mut want, at.matrix_from(DVec3::ZERO), sprite, id(entity));
        }
        for &(entity, at, mesh) in &meshes {
            want.push_draw(at.matrix_from(DVec3::ZERO), &mesh, id(entity).get());
        }
        let mut drawn = |world: &World, scratch: &mut Scratch| {
            let mut draws = Draws::default();
            let shaders = &mut shaders;
            draw_world(
                world,
                &Past::default(),
                &Placements::of(world, &Past::default(), 1.0),
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                shaders,
                &mut Fonts::new(&mut Textures::default()),
                scratch,
            );
            draws
        };
        let mut kept = Scratch::default();
        assert_eq!(drawn(&world, &mut kept), want);
        // `==` takes -0.0 for 0.0, so matrices match whichever zero they're at.
        let (flipped, ..) = sprites[0];
        let at = world.get_mut::<Transform>(flipped).expect("alive");
        at.translation.z = -at.translation.z;
        assert_eq!(drawn(&world, &mut kept), want, "a scratch kept");
        assert_eq!(drawn(&world, &mut Scratch::default()), want);
    }

    /// Children draw where their ancestors carry them, back to front by world z.
    ///
    /// - A child of a drawless pivot, between two roots where its own z would put it under both.
    /// - A grandchild whose table predates its parent's.
    /// - Children with a sprite and mesh, two at one z after the first in their table.
    /// - The child of an ancestor without a transform.
    ///
    /// Ancestors turn and scale unevenly. Those don't commute, so reversed multiplication shows.
    /// Drawing again in the same scratch takes no more memory.
    #[test]
    fn children_draw_where_their_ancestors_carry_them() {
        let mut shaders = Shaders::default();
        let (triangle, flat) = flat_triangle(&mut shaders);
        let placed = |x: f32, z: f32, turn: f32, scale: [f32; 2]| Transform {
            translation: Vec3::new(x, 0.25 * x, z).as_dvec3(),
            rotation: Quat::from_rotation_z(turn),
            scale: Vec3::new(scale[0], scale[1], 1.0),
        };
        let sprite = |n: f32| Sprite {
            color: Vec4::splat(n),
            ..Sprite::default()
        };
        let mut world = World::default();
        let low = placed(1.0, 0.3, 0.0, [1.0; 2]);
        let lowest = world.spawn((low, sprite(1.0)));
        let high = placed(2.0, 0.5, 0.0, [1.0; 2]);
        let highest = world.spawn((high, sprite(2.0)));
        let pivot_at = placed(0.5, 0.4, 0.7, [2.0, 0.5]);
        let pivot = world.spawn(pivot_at);
        let grand_at = placed(0.25, 0.02, -1.1, [0.5, 1.5]);
        let grand = world.spawn((grand_at, sprite(3.0), Marked));
        let middle_at = placed(1.0, 0.01, 0.3, [1.5, 0.75]);
        let middle = world.spawn((middle_at, sprite(4.0)));
        let mesh_at = placed(-0.5, 0.03, 0.2, [0.5, 2.0]);
        let mesh = MeshDraw::new(triangle, flat, Vec4::splat(5.0));
        let meshed = world.spawn((mesh_at, sprite(5.0), mesh));
        let twins_at = [-1.5, -2.5].map(|x| placed(x, 0.035, 0.9, [1.0, 0.5]));
        let twins = twins_at.map(|at| world.spawn((at, sprite(7.0), mesh)));
        let bare = world.spawn(Marked);
        let kid_at = placed(-1.0, 0.05, -0.4, [1.0, 3.0]);
        let kid = world.spawn((kid_at, sprite(6.0)));
        for (child, parent) in [
            (grand, middle),
            (middle, pivot),
            (meshed, middle),
            (twins[0], middle),
            (twins[1], middle),
            (bare, pivot),
            (kid, bare),
        ] {
            world.set_parent(child, Some(parent)).expect("no cycle");
        }

        // Back to front: 0.3, 0.41, 0.43, 0.44, 0.445, 0.45 and 0.5 in the world. Each child's
        // matrix is its parent's times its own, from the root down. At one z, sprites go under
        // meshes, each in ID order.
        let id = |entity: Entity| world.id(entity).expect("alive");
        let [lowest, middle_id, grand, meshed, kid, highest] =
            [lowest, middle, grand, meshed, kid, highest].map(id);
        let mut twins = [0, 1].map(|i| (id(twins[i]), twins_at[i]));
        twins.sort_by_key(|&(id, _)| id);
        let [pivot, middle] = [pivot_at.matrix(), middle_at.matrix()];
        let twins = twins.map(|(id, at)| (id, pivot * middle * at.matrix()));
        let mut want = Draws::default();
        want.draw_scene();
        sprite_of(&mut want, low.matrix_from(DVec3::ZERO), sprite(1.0), lowest);
        sprite_of(
            &mut want,
            from_origin(pivot * middle, DVec3::ZERO),
            sprite(4.0),
            middle_id,
        );
        let grandchild = pivot * middle * grand_at.matrix();
        sprite_of(
            &mut want,
            from_origin(grandchild, DVec3::ZERO),
            sprite(3.0),
            grand,
        );
        let meshed_at = pivot * middle * mesh_at.matrix();
        sprite_of(
            &mut want,
            from_origin(meshed_at, DVec3::ZERO),
            sprite(5.0),
            meshed,
        );
        want.push_draw(from_origin(meshed_at, DVec3::ZERO), &mesh, meshed.get());
        for (id, twin) in twins {
            sprite_of(&mut want, from_origin(twin, DVec3::ZERO), sprite(7.0), id);
        }
        for (id, twin) in twins {
            want.push_draw(from_origin(twin, DVec3::ZERO), &mesh, id.get());
        }
        sprite_of(
            &mut want,
            from_origin(pivot * kid_at.matrix(), DVec3::ZERO),
            sprite(6.0),
            kid,
        );
        sprite_of(
            &mut want,
            high.matrix_from(DVec3::ZERO),
            sprite(2.0),
            highest,
        );
        let mut scratch = Scratch::default();
        let mut draws = Draws::default();
        let shaders = &mut shaders;
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            shaders,
            &mut Fonts::new(&mut Textures::default()),
            &mut scratch,
        );
        assert_eq!(draws, want);
        let before = held(&scratch);
        let mut again = Draws::default();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut again,
            shaders,
            &mut Fonts::new(&mut Textures::default()),
            &mut scratch,
        );
        assert_eq!(again, want);
        assert_eq!(held(&scratch), before, "drawing again takes no more memory");
    }

    /// Sprites, some with meshes, at one z across four tables draw the same from a kept scratch as
    /// from a fresh one after each change:
    ///
    /// - Nothing (takes no more memory).
    /// - The world replaced by another spawned the same way: same tables, rows, z's and change
    ///   count, other IDs.
    /// - Entities despawned and others spawned in their tables, so only which entity is in a row
    ///   shows.
    /// - Two entities trading tables.
    /// - A z set, which moves no row.
    /// - Two meshes made opaque, one set to another mesh, its z set, and it set to blend again.
    /// - Only a spawn and a despawn.
    #[test]
    fn a_kept_scratch_draws_as_a_fresh_one_does() {
        let mut shaders = Shaders::default();
        let (triangle, flat) = flat_triangle(&mut shaders);
        let opaque = flat_color(&mut shaders, Blend::Opaque);
        // Each told apart by its x and its color.
        let mut n = 0.0;
        let mut spawn = |world: &mut World, meshed: bool, marked: bool| {
            n += 1.0;
            let at = Transform {
                translation: Vec3::new(n, 0.0, 0.5).as_dvec3(),
                ..Transform::IDENTITY
            };
            let sprite = Sprite {
                color: Vec4::splat(n),
                ..Sprite::default()
            };
            let mesh = MeshDraw::new(triangle, flat, Vec4::splat(n));
            match (meshed, marked) {
                (false, false) => world.spawn((at, sprite)),
                (true, false) => world.spawn((at, sprite, mesh)),
                (false, true) => world.spawn((at, sprite, Marked)),
                (true, true) => world.spawn((at, sprite, mesh, Marked)),
            }
        };
        // The same tables, rows and z's in any world.
        let mut populate = |world: &mut World| -> Vec<Entity> {
            (0..12)
                .map(|i| spawn(world, i % 2 == 0, i % 3 == 0))
                .collect()
        };
        let mut world = World::default();
        populate(&mut world);
        // Each frame moves the world's change tick on, like the engine's frames do.
        let mut step = |world: &mut World, kept: &mut Scratch, what: &str| {
            let mut draws = Draws::default();
            let shaders = &mut shaders;
            draw_world(
                world,
                &Past::default(),
                &Placements::of(world, &Past::default(), 1.0),
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                shaders,
                &mut Fonts::new(&mut Textures::default()),
                kept,
            );
            let mut fresh = Draws::default();
            draw_world(
                world,
                &Past::default(),
                &Placements::of(world, &Past::default(), 1.0),
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut fresh,
                shaders,
                &mut Fonts::new(&mut Textures::default()),
                &mut Scratch::default(),
            );
            assert_eq!(draws, fresh, "after {what}");
            world.advance();
        };
        let mut kept = Scratch::default();
        step(&mut world, &mut kept, "the first frame");
        let before = held(&kept);
        step(&mut world, &mut kept, "nothing");
        assert_eq!(held(&kept), before, "drawing again takes no more memory");
        world = World::default();
        let mut entities = populate(&mut world);
        step(&mut world, &mut kept, "the world replaced");
        // Each round despawns one entity and spawns another into its table, keeping its length. So
        // a stale scratch's order would draw other entities' rows.
        for round in 0..20 {
            let gone = entities.swap_remove(round * 7 % entities.len());
            let meshed = world.get::<MeshDraw>(gone).is_some();
            let marked = world.get::<Marked>(gone).is_some();
            world.despawn(gone).expect("alive");
            entities.push(spawn(&mut world, meshed, marked));
            step(
                &mut world,
                &mut kept,
                "one despawned and another spawned in its table",
            );
        }
        let of = |meshed: bool, marked: bool| {
            let found = entities.iter().copied().find(|&entity| {
                world.get::<MeshDraw>(entity).is_some() == meshed
                    && world.get::<Marked>(entity).is_some() == marked
            });
            found.expect("one of each")
        };
        let (plain, marked, lowered) = (of(false, false), of(false, true), of(true, true));
        let other = of(true, false);
        world.insert(plain, Marked).expect("alive");
        world.remove::<Marked>(marked).expect("alive");
        step(&mut world, &mut kept, "two entities trading tables");
        let z = |world: &mut World, z| {
            let at = world.get_mut::<Transform>(lowered).expect("placed");
            at.translation.z = z;
        };
        z(&mut world, 0.25);
        step(&mut world, &mut kept, "a z set");
        z(&mut world, 0.5);
        step(&mut world, &mut kept, "the z set back");
        // Two meshes are made opaque, so they draw first, by their meshes. One is set to another
        // mesh, swapping them without moving a row or changing a z. Its z is set, changing nothing.
        // Then it is set to blend again.
        let mut meshes = Meshes::default();
        let others: [_; 3] = std::array::from_fn(|_| add_triangle(&mut meshes));
        let set = |world: &mut World, entity, draw| {
            *world.get_mut::<MeshDraw>(entity).expect("meshed") = draw;
        };
        set(
            &mut world,
            lowered,
            MeshDraw::new(others[0], opaque, Vec4::ONE),
        );
        set(
            &mut world,
            other,
            MeshDraw::new(others[1], opaque, Vec4::ONE),
        );
        step(&mut world, &mut kept, "two meshes made opaque");
        set(
            &mut world,
            lowered,
            MeshDraw::new(others[2], opaque, Vec4::ONE),
        );
        step(&mut world, &mut kept, "an opaque mesh set to another mesh");
        z(&mut world, 0.25);
        step(&mut world, &mut kept, "an opaque mesh's z set");
        set(
            &mut world,
            lowered,
            MeshDraw::new(triangle, flat, Vec4::ONE),
        );
        step(&mut world, &mut kept, "an opaque mesh set to blend");
        entities.push(spawn(&mut world, true, false));
        step(&mut world, &mut kept, "a spawn");
        world.despawn(entities.swap_remove(1)).expect("alive");
        step(&mut world, &mut kept, "a despawn");
    }

    /// Opaque meshes are left to the renderer's scene, under a parent too. Blending meshes and
    /// sprites draw back to front after the scene.
    #[test]
    fn opaque_meshes_are_left_to_the_scene() {
        let (mut shaders, mut meshes) = (Shaders::default(), Meshes::default());
        let opaque = flat_color(&mut shaders, Blend::Opaque);
        let blended = flat_color(&mut shaders, Blend::Alpha);
        let triangle = add_triangle(&mut meshes);
        let mut world = World::default();
        for i in 0..4 {
            let draw = MeshDraw::new(triangle, opaque, Vec4::splat(i as f32));
            world.spawn((at_x(i as f32, 0.1 * i as f32), draw));
        }
        let pivot = world.spawn(at_x(-1.0, 0.2));
        let draw = MeshDraw::new(triangle, opaque, Vec4::splat(16.0));
        let child = world.spawn((at_x(0.5, 0.05), draw));
        world.set_parent(child, Some(pivot)).expect("no cycle");
        let sprite = |n: f32| Sprite {
            color: Vec4::splat(n),
            ..Sprite::default()
        };
        let (near, far) = (at_x(17.0, 0.1), at_x(18.0, 0.0));
        let nearer = world.spawn((near, sprite(17.0)));
        let farther = world.spawn((far, sprite(18.0)));
        let blending_at = at_x(19.0, 0.15);
        let blending = MeshDraw::new(triangle, blended, Vec4::splat(19.0));
        let blender = world.spawn((blending_at, blending));
        // A mesh that blends among opaque ones of its table.
        let among = MeshDraw::new(triangle, blended, Vec4::splat(20.0));
        let among_at = at_x(20.0, 0.3);
        let amid = world.spawn((among_at, among));

        let id = |entity: Entity| world.id(entity).expect("alive");
        let mut expected = Draws::default();
        expected.draw_scene();
        sprite_of(
            &mut expected,
            far.matrix_from(DVec3::ZERO),
            sprite(18.0),
            id(farther),
        );
        sprite_of(
            &mut expected,
            near.matrix_from(DVec3::ZERO),
            sprite(17.0),
            id(nearer),
        );
        expected.push_draw(
            blending_at.matrix_from(DVec3::ZERO),
            &blending,
            id(blender).get(),
        );
        expected.push_draw(among_at.matrix_from(DVec3::ZERO), &among, id(amid).get());
        let mut draws = Draws::default();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut shaders,
            &mut Fonts::new(&mut Textures::default()),
            &mut Scratch::default(),
        );
        assert_eq!(draws, expected);
    }

    /// A blending model's draw takes its entity's tint times its ancestors', and its emissive plus
    /// theirs. A root's draw takes its own. A draw through another shader takes neither.
    #[test]
    fn blending_model_draws_take_their_tints_and_emissives() {
        let mut shaders = Shaders::default();
        let model = model_draw(&mut shaders, AlphaMode::Blend);
        let flat = flat_color(&mut shaders, Blend::Alpha);
        let flat = MeshDraw::new(add_triangle(&mut Meshes::default()), flat, Vec4::ONE);
        let at = |x: f32, z: f32| Transform {
            translation: DVec3::new(f64::from(x), 0.0, f64::from(z)),
            ..Transform::IDENTITY
        };
        let (red, half) = (Vec4::new(1.0, 0.0, 0.0, 1.0), Vec4::splat(0.5));
        let mut world = World::default();
        let orange = Vec3::new(2.0, 1.0, 0.0);
        let root = world.spawn((at(1.0, 0.1), model, Tint(red), Emissive(orange)));
        let child = world.spawn((at(0.5, 0.1), model, Tint(half)));
        let other = world.spawn((at(2.0, 0.3), flat, Tint(half), Emissive(orange)));
        world.set_parent(child, Some(root)).expect("no cycle");
        let id = |entity: Entity| world.id(entity).expect("alive").get();
        let mut want = Draws::default();
        want.draw_scene();
        let (root_at, carried) = (at(1.0, 0.1).matrix(), at(0.5, 0.1).matrix());
        let shaded = |tint| model.tinted(tint, &shaders).emitting(orange, &shaders);
        let wanted = [
            (root_at, shaded(red), root),
            (root_at * carried, shaded(red * half), child),
            (at(2.0, 0.3).matrix(), flat, other),
        ];
        for (matrix, draw, entity) in wanted {
            want.push_draw(from_origin(matrix, DVec3::ZERO), &draw, id(entity));
        }
        let mut draws = Draws::default();
        // The material of `model_draw`'s draws.
        let mut scratch = Scratch {
            materials: 1,
            ..Scratch::default()
        };
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut shaders,
            &mut Fonts::new(&mut Textures::default()),
            &mut scratch,
        );
        assert_eq!(draws, want);
    }

    /// Sprites, circles and text multiply their colors by their entity's tint.
    ///
    /// A root's tint is its own. A child's is its own times its ancestors', a drawless pivot's
    /// included. An untinted sprite draws as it is.
    #[test]
    fn sprites_circles_and_text_take_their_tints() {
        let (red, half) = (Vec4::new(1.0, 0.0, 0.0, 1.0), Vec4::splat(0.5));
        let sprite = Sprite {
            color: Vec4::new(0.2, 0.4, 0.6, 0.8),
            ..Sprite::default()
        };
        let circle = Circle {
            color: Vec4::new(0.8, 0.6, 0.4, 1.0),
            ..Circle::default()
        };
        let text = Text {
            text: "Hi".to_owned(),
            ..Text::default()
        };
        let mut world = World::default();
        let root = world.spawn((at_x(1.0, 0.1), sprite, Tint(red)));
        let plain = world.spawn((at_x(2.0, 0.2), sprite));
        let pivot = world.spawn((at_x(3.0, 0.0), Tint(half)));
        let ringed = world.spawn((at_x(0.5, 0.3), circle, Tint(red)));
        let effects = TextEffects {
            outline: 0.05,
            shadow: Vec2::new(0.0, -0.1),
            shadow_color: Vec4::new(0.1, 0.2, 0.3, 1.0),
            ..TextEffects::default()
        };
        let label = world.spawn((at_x(-0.5, 0.4), text.clone(), effects));
        for child in [ringed, label] {
            world.set_parent(child, Some(pivot)).expect("no cycle");
        }

        let id = |entity: Entity| world.id(entity).expect("alive");
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let mut shaders = Shaders::default();
        let mut want = Draws::default();
        want.draw_scene();
        let red_sprite = Sprite {
            color: sprite.color * red,
            ..sprite
        };
        let root_at = at_x(1.0, 0.1).matrix_from(DVec3::ZERO);
        sprite_of(&mut want, root_at, red_sprite, id(root));
        let plain_at = at_x(2.0, 0.2).matrix_from(DVec3::ZERO);
        sprite_of(&mut want, plain_at, sprite, id(plain));
        let carried =
            |local: Transform| from_origin(at_x(3.0, 0.0).matrix() * local.matrix(), DVec3::ZERO);
        let both = Circle {
            color: circle.color * (half * red),
            ..circle
        };
        let ring = (carried(at_x(0.5, 0.3)), both, id(ringed).get());
        want.extend_circles(&mut shaders, iter::once(ring));
        // A text's tint fades its outline and shadow with it, and leaves them their own colors.
        let mut style = text.style();
        style.color *= half;
        let mut faded = effects;
        faded.outline_color.w = 0.5;
        faded.shadow_color.w = 0.5;
        let set = |fonts: &mut Fonts| -> Vec<_> {
            let (at, id) = (carried(at_x(-0.5, 0.4)), id(label).get());
            let glyphs = fonts.lay_out_with(at, &text.text, &style, id, text.text.len(), &faded);
            glyphs.collect()
        };
        assert!(
            set(&mut fonts).is_empty(),
            "drawn once its glyphs are baked"
        );
        fonts.place(&mut textures);
        let glyphs = set(&mut fonts);
        assert_eq!(
            glyphs.len(),
            6,
            "a glyph a letter, its outline's and its shadow's"
        );
        want.extend_glyphs(&mut shaders, glyphs.into_iter());
        let mut draws = Draws::default();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut Shaders::default(),
            &mut fonts,
            &mut Scratch::default(),
        );
        assert_eq!(draws, want);
    }

    /// A layer that fills the view draws a sheet's cell, and what it carries, again each repeat as
    /// far as the view reaches. One that doesn't, or a view that isn't straight down, draws once.
    #[test]
    fn a_layer_that_fills_the_view_draws_each_repeat() {
        let cell = [Vec2::new(1.0 / 66.0, 0.0), Vec2::new(65.0 / 66.0, 1.0)];
        let strip = Sprite {
            rect: cell,
            ..Sprite::default()
        };
        let layer = |fill| Parallax {
            scroll: Vec2::new(0.5, 1.0),
            repeat: Vec2::new(8.0, 0.0),
            fill,
            ..Parallax::default()
        };
        // The game's view is at 20, so the layer draws a repeat on from 10: at 18.
        let seen = [Vec2::new(10.0, -5.0), Vec2::new(30.0, 5.0)];
        for (fill, view, drawn) in [
            (true, Some(seen), &[18.0, 10.0, 26.0, 34.0][..]),
            (false, Some(seen), &[18.0]),
            (true, None, &[18.0]),
        ] {
            let mut world = World::default();
            let far = world.spawn((at_x(0.0, 0.0), strip, layer(fill)));
            let tree = world.spawn((at_x(1.0, 0.5), Sprite::default()));
            world.set_parent(tree, Some(far)).expect("alive");
            let mut want = Draws::default();
            want.draw_scene();
            for (entity, x, z, sprite) in
                [(far, 0.0, 0.0, strip), (tree, 1.0, 0.5, Sprite::default())]
            {
                let id = world.id(entity).expect("alive");
                for at in drawn {
                    let at = at_x(at + x, z).matrix_from(DVec3::ZERO);
                    sprite_of(&mut want, at, sprite, id);
                }
            }
            let mut scratch = Scratch {
                view,
                ..Scratch::default()
            };
            let mut draws = Draws::default();
            let past = Past::default();
            draw_world(
                &world,
                &past,
                &Placements::of(&world, &past, 1.0),
                (1.0, DVec3::ZERO),
                Some(DVec3::new(20.0, 0.0, 10.0)),
                Quat::IDENTITY,
                0,
                &mut draws,
                &mut Shaders::default(),
                &mut Fonts::new(&mut Textures::default()),
                &mut scratch,
            );
            assert_eq!(draws, want, "{fill} {view:?}");
        }
    }

    /// A sprite with a flipbook draws its cell before any tick has set its `rect`, flipped where
    /// its `rect` is, and inside its gutter where a sheet clip plays it. The world keeps the `rect`
    /// it had.
    #[test]
    fn sprites_draw_their_flipbooks_cell_untouched_by_ticks() {
        let flipbook = Flipbook {
            columns: 4,
            rows: 2,
            first: 5,
            ..Flipbook::default()
        };
        let flipped = Sprite {
            rect: [Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)],
            ..Sprite::default()
        };
        let mut world = World::default();
        let plain = world.spawn((at_x(1.0, 0.0), Sprite::default()));
        let played = world.spawn((at_x(2.0, 0.0), Sprite::default(), flipbook));
        let mirrored = world.spawn((at_x(3.0, 0.0), flipped, flipbook));
        let sheet = Textures::default().add("sheet", [1, 1], &[0; 4], Mipmaps::None);
        let sheet = sheet.expect("a texture");
        let cells = [[16, 8], [2, 2]];
        let cells = SheetCells::from_parts(cells, (1, 4), (None, 1.0), [0.0; 2], &[]);
        let described = Described {
            cells,
            normal: None,
            surface: None,
            packed: None,
        };
        (world.assets_mut()).add_texture(sheet, "sheet.png".into(), "sheet".into());
        world.assets_mut().set_sheet(sheet, Some(described));
        let drawn = Sprite {
            texture: Some(sheet),
            ..Sprite::default()
        };
        let clipped = world.spawn((at_x(4.0, 0.0), drawn, flipbook, SheetClip::default()));
        let id = |entity: Entity| world.id(entity).expect("alive");
        let mut want = Draws::default();
        want.draw_scene();
        // Cell 5 is the second column of the second row.
        let cell = [Vec2::new(0.25, 0.5), Vec2::new(0.5, 1.0)];
        let mirror = [Vec2::new(0.5, 0.5), Vec2::new(0.25, 1.0)];
        let inside = [Vec2::new(5.0 / 16.0, 0.625), Vec2::new(7.0 / 16.0, 0.875)];
        let mut drawn = [
            (plain, 1.0, None, Sprite::default().rect),
            (played, 2.0, None, cell),
            (mirrored, 3.0, None, mirror),
            (clipped, 4.0, Some(sheet), inside),
        ];
        // One z draws in ID order.
        drawn.sort_by_key(|&(entity, ..)| id(entity));
        for (entity, x, texture, rect) in drawn {
            let sprite = Sprite {
                texture,
                rect,
                ..Sprite::default()
            };
            sprite_of(
                &mut want,
                at_x(x, 0.0).matrix_from(DVec3::ZERO),
                sprite,
                id(entity),
            );
        }
        let mut draws = Draws::default();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut Shaders::default(),
            &mut Fonts::new(&mut Textures::default()),
            &mut Scratch::default(),
        );
        assert_eq!(draws, want);
        let kept = world.get::<Sprite>(played).expect("alive").rect;
        assert_eq!(kept, Sprite::default().rect);
    }

    /// Circles draw among the rest back to front by z. At one z they draw over sprites and under
    /// blending meshes, each in ID order with their entities' IDs. Children draw where ancestors
    /// carry them.
    #[test]
    fn circles_draw_over_sprites_and_under_meshes() {
        let mut shaders = Shaders::default();
        let (triangle, flat) = flat_triangle(&mut shaders);
        let circle = |n: f32| Circle {
            color: Vec4::splat(n),
            ..Circle::default()
        };
        let sprite = |n: f32| Sprite {
            color: Vec4::splat(n),
            ..Sprite::default()
        };
        let mesh = MeshDraw::new(triangle, flat, Vec4::ONE);
        let mut world = World::default();
        let far = world.spawn((at_x(1.0, 0.2), circle(1.0)));
        let all = world.spawn((at_x(2.0, 0.5), sprite(2.0), circle(2.0), mesh));
        let near = world.spawn((at_x(3.0, 0.5), circle(3.0)));
        let parent = world.spawn(at_x(10.0, 0.0));
        let child = world.spawn((at_x(4.0, 0.3), circle(4.0)));
        world.set_parent(child, Some(parent)).expect("no cycle");

        // At 0.2, 0.3 and 0.5 in the world. At 0.5: the sprite, both circles by ID, then the mesh.
        let id = |entity: Entity| world.id(entity).expect("alive");
        let mut pair = [(all, 2.0), (near, 3.0)].map(|(entity, x)| (id(entity), x));
        pair.sort_by_key(|&(id, _)| id);
        let mut want = Draws::default();
        want.draw_scene();
        let carried = at_x(10.0, 0.0).matrix() * at_x(4.0, 0.3).matrix();
        let circles = [
            (at_x(1.0, 0.2).matrix_from(DVec3::ZERO), 1.0, id(far)),
            (from_origin(carried, DVec3::ZERO), 4.0, id(child)),
        ];
        for (matrix, n, id) in circles {
            want.extend_circles(&mut shaders, iter::once((matrix, circle(n), id.get())));
        }
        sprite_of(
            &mut want,
            at_x(2.0, 0.5).matrix_from(DVec3::ZERO),
            sprite(2.0),
            id(all),
        );
        let pair = pair.map(|(id, x)| (at_x(x, 0.5).matrix_from(DVec3::ZERO), circle(x), id.get()));
        want.extend_circles(&mut shaders, pair.into_iter());
        want.push_draw(
            at_x(2.0, 0.5).matrix_from(DVec3::ZERO),
            &mesh,
            id(all).get(),
        );
        let mut draws = Draws::default();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut shaders,
            &mut Fonts::new(&mut Textures::default()),
            &mut Scratch::default(),
        );
        assert_eq!(draws, want);
    }

    /// A line's items draw over its own sprite, front first, each its kind's sprite of the world's
    /// [`ItemLooks`](crate::ItemLooks), and only those the view sees.
    #[test]
    fn items_on_lines_draw_over_the_line_where_the_view_sees_them() {
        let sprite = |n: f32| Sprite {
            color: Vec4::splat(n),
            ..Sprite::default()
        };
        let mut world = World::default();
        world.spawn(crate::ItemLooks {
            size: 0.25,
            sprites: vec![sprite(1.0), sprite(2.0)],
        });
        let mut belt = Belt::default();
        // At 8, 4, 1 and 0 units along it; a kind of 7 has no look.
        for (at, kind) in [(2048, 0), (1024, 1), (256, 1), (128, 7), (0, 0)] {
            assert!(belt.insert(at, kind));
        }
        let line = world.spawn((Transform::IDENTITY, sprite(3.0), belt));
        let id = world.id(line).expect("alive");
        let mut want = Draws::default();
        want.draw_scene();
        sprite_of(&mut want, Mat4::IDENTITY, sprite(3.0), id);
        for (x, n) in [(1.0, 2.0), (0.0, 1.0)] {
            let mut at = Mat4::from_scale(Vec3::new(0.25, 0.25, 1.0));
            at.w_axis = Vec4::new(x, 0.0, 0.0, 1.0);
            sprite_of(&mut want, at, sprite(n), id);
        }
        let mut scratch = Scratch {
            view: Some([Vec2::new(-1.0, -1.0), Vec2::new(3.0, 1.0)]),
            ..Scratch::default()
        };
        let mut draws = Draws::default();
        for _ in 0..2 {
            draws.clear();
            draw_world(
                &world,
                &Past::default(),
                &Placements::of(&world, &Past::default(), 1.0),
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                &mut Shaders::default(),
                &mut Fonts::new(&mut Textures::default()),
                &mut scratch,
            );
            assert_eq!(draws, want);
        }
    }

    fn generated_tiles() -> crate::TileWorld {
        crate::TileWorld {
            legend: ['#', ' ', 'g', 'd', 'o', '~']
                .map(|it| crate::Tile::new(it, 0))
                .into_iter()
                .collect(),
            ..crate::TileWorld::default()
        }
    }

    fn draw_tiles(world: &World, origin: DVec3, view: [Vec2; 2]) -> (Draws, usize) {
        let mut scratch = Scratch {
            view: Some(view),
            ..Scratch::default()
        };
        let mut draws = Draws::default();
        let past = Past::default();
        let placed = Placements::of(world, &past, 1.0);
        // Chunks made in a frame draw from the next.
        for _ in 0..2 {
            draws.clear();
            draw_world(
                world,
                &past,
                &placed,
                (1.0, origin),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                &mut Shaders::default(),
                &mut Fonts::new(&mut Textures::default()),
                &mut scratch,
            );
        }
        (draws, scratch.tile_worlds.kept())
    }

    /// Each visible chunk draws the same tiles even billions of units from the origin.
    #[test]
    fn a_tile_world_draws_the_chunks_seen_as_precisely_far_out() {
        let draw = |at: DVec3, view, chunks| {
            let mut world = World::seeded(1);
            world.register::<Sprite>().expect("registered");
            world.spawn((
                Transform::from_translation(at),
                generated_tiles(),
                crate::TileGen::default(),
            ));
            let (draws, kept) = draw_tiles(&world, at, view);
            assert_eq!(kept, chunks, "made where seen");
            assert_eq!(draws.len(), 1024 * chunks);
            draws
        };
        let four = [Vec2::new(1.0, -63.0), Vec2::new(63.0, -1.0)];
        let near = draw(DVec3::ZERO, four, 4);
        let one = [Vec2::new(33.0, -63.0), Vec2::new(63.0, -33.0)];
        draw(DVec3::ZERO, one, 1);
        let far = DVec3::new(3.0e9, -7.0e9, 0.0);
        assert_same_draws(&draw(far, four, 4), &near, format_args!("far out"));
    }

    // Off the tile centers so the walker's transform identifies it among the tiles.
    fn walker_at() -> Transform {
        Transform::from_translation(DVec3::new(4.25, -4.75, 0.0))
    }

    #[track_caller]
    fn check_walker(world: &World, bottom: f32, tiles: usize, visible: bool) {
        let view = [Vec2::new(1.0, bottom), Vec2::new(31.0, -1.0)];
        let (draws, _) = draw_tiles(world, DVec3::ZERO, view);
        let at = walker_at().matrix_from(DVec3::ZERO);
        let walkers = draws
            .transforms()
            .iter()
            .filter(|&&matrix| matrix == at)
            .count();
        assert_eq!(walkers, usize::from(visible), "walker at its position");
        assert_eq!(draws.len() - walkers, tiles, "tiles and roof pieces");
    }

    /// A standing sprite draws once with the tiles. Without a tile world it doesn't draw.
    #[test]
    fn a_sprite_standing_on_a_tile_world_draws_once_with_it() {
        let mut world = World::seeded(1);
        world.register::<Stands>().expect("registered");
        let ground = world.spawn((
            Transform::default(),
            generated_tiles(),
            crate::TileGen::default(),
        ));
        let walker = world.spawn((walker_at(), Sprite::default()));
        world.set_parent(walker, Some(ground)).expect("parented");
        check_walker(&world, -31.0, 1024, true);
        world.insert(walker, Stands).expect("alive");
        check_walker(&world, -31.0, 1024, true);
        world.set_parent(walker, None).expect("unparented");
        check_walker(&world, -31.0, 1024, false);
    }

    fn check_roof(tiles: crate::TileWorld, bottom: f32, covered: usize) {
        let mut world = World::seeded(1);
        world.register::<Peeks>().expect("registered");
        let room = tiles.room_roof.is_some();
        let ground = world.spawn((Transform::default(), tiles));
        if room {
            world
                .insert(ground, crate::PathGrid::default())
                .expect("alive");
        }
        let walker = world.spawn((walker_at(), Sprite::default(), Stands));
        world.set_parent(walker, Some(ground)).expect("parented");
        check_walker(&world, bottom, covered, false);
        world.insert(walker, Peeks).expect("alive");
        check_walker(&world, bottom, 1024, true);
    }

    #[test]
    fn a_sprite_under_a_roof_draws_only_if_it_peeks() {
        // Every tile is a space roofed by M.
        let tiles = crate::TileWorld {
            legend: [' ', 'M']
                .map(|it| crate::Tile::new(it, 0))
                .into_iter()
                .collect(),
            roofs: vec![crate::Roof::new(" ", 'M')],
            ..crate::TileWorld::default()
        };
        check_roof(tiles, -31.0, 1024);
    }

    #[test]
    fn a_sprite_in_a_roofed_room_draws_only_if_it_peeks() {
        let mut tiles = crate::TileWorld {
            legend: vec![
                crate::Tile::new(' ', 0),
                crate::Tile::new('#', 1).solid(),
                crate::Tile::new('R', 2).joined(crate::Joins::Dual, "", ""),
            ]
            .into(),
            room_roof: Some(crate::RoomRoof::new('R')),
            ..crate::TileWorld::default()
        };
        for (x, y) in (2..=6).flat_map(|x| (2..=6).map(move |y| (x, y))) {
            if x == 2 || x == 6 || y == 2 || y == 6 {
                tiles.set(None::<&crate::TileGen>, [x, y], '#');
            }
        }
        // The roof rises two rows. Its eaves extend one tile beyond each wall, with a piece
        // at each of the 8 by 8 corners around the covered tiles.
        check_roof(tiles, -29.0, 1024 + 64);
    }

    /// Text draws among the rest back to front by z. At one z it draws over circles and under
    /// blending meshes.
    ///
    /// Its glyphs are its entity's draws, placed by its transform. Text naming no font uses the
    /// engine's own font. Its glyphs bake as it's first drawn, into the pages every context keeps.
    #[test]
    fn text_draws_over_circles_and_under_meshes() {
        let mut shaders = Shaders::default();
        let (triangle, flat) = flat_triangle(&mut shaders);
        let mesh = MeshDraw::new(triangle, flat, Vec4::ONE);
        let text = Text {
            text: "Hi".to_owned(),
            ..Text::default()
        };
        let mut world = World::default();
        let all = world.spawn((at_x(2.0, 0.5), Circle::default(), text.clone(), mesh));
        let far = world.spawn((at_x(1.0, 0.2), text.clone()));
        let id = |entity: Entity| world.id(entity).expect("alive").get();
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let unbaked = fonts.lay_out(Mat4::IDENTITY, &text.text, &text.style(), 0);
        assert_eq!(unbaked.count(), 0, "drawn once its glyphs are baked");
        fonts.place(&mut textures);
        let mut want = Draws::default();
        want.draw_scene();
        let glyphs = |fonts: &mut Fonts, at: Transform, entity| {
            let laid: Vec<_> = fonts
                .lay_out(
                    at.matrix_from(DVec3::ZERO),
                    &text.text,
                    &text.style(),
                    id(entity),
                )
                .collect();
            assert_eq!(laid.len(), 2, "a glyph a letter");
            assert!(
                laid.iter()
                    .all(|(_, glyph, _)| glyph.field == fonts.pages()[0])
            );
            laid
        };
        want.extend_glyphs(
            &mut shaders,
            glyphs(&mut fonts, at_x(1.0, 0.2), far).into_iter(),
        );
        let circle = (
            at_x(2.0, 0.5).matrix_from(DVec3::ZERO),
            Circle::default(),
            id(all),
        );
        want.extend_circles(&mut shaders, iter::once(circle));
        want.extend_glyphs(
            &mut shaders,
            glyphs(&mut fonts, at_x(2.0, 0.5), all).into_iter(),
        );
        want.push_draw(at_x(2.0, 0.5).matrix_from(DVec3::ZERO), &mesh, id(all));
        let mut draws = Draws::default();
        let scratch = &mut Scratch::default();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut shaders,
            &mut fonts,
            scratch,
        );
        assert_eq!(draws, want);
    }

    /// Hidden texts draw nothing, and what else their entities have draws on.
    #[test]
    fn hidden_texts_draw_nothing() {
        let text = || Text {
            text: "Hi".to_owned(),
            ..Text::default()
        };
        let drawn = |texts: bool, hides_texts: bool| {
            let mut world = World::seeded(1);
            let both = world.spawn((at_x(2.0, 0.5), Circle::default()));
            if texts {
                world.insert(both, text()).expect("alive");
                world.spawn((at_x(1.0, 0.2), text()));
            }
            let scratch = &mut Scratch {
                hides_texts,
                ..Scratch::default()
            };
            between_ticks(
                &world,
                &mut Past::default(),
                1.0,
                scratch,
                &mut Shaders::default(),
            )
        };
        assert_eq!(drawn(true, true), drawn(false, false));
        assert_ne!(drawn(true, false), drawn(false, false));
    }

    fn at_x(x: f32, z: f32) -> Transform {
        Transform {
            translation: Vec3::new(x, 0.0, z).as_dvec3(),
            ..Transform::IDENTITY
        }
    }

    /// What `world` draws `alpha` of the way between ticks, through `shaders`.
    fn between_ticks(
        world: &World,
        past: &mut Past,
        alpha: f32,
        scratch: &mut Scratch,
        shaders: &mut Shaders,
    ) -> Draws {
        past.resolve(world);
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        // The glyphs of the tests' texts baked, so they draw.
        let style = Text::default().style();
        fonts
            .lay_out(Mat4::IDENTITY, "Hi", &style, 0)
            .for_each(drop);
        fonts.place(&mut textures);
        let mut draws = Draws::default();
        draw_world(
            world,
            past,
            &Placements::of(world, past, alpha),
            (alpha, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            shaders,
            &mut fonts,
            scratch,
        );
        draws
    }

    /// A cut sprite moving between ticks draws with where the frame before drew it, so TAA follows
    /// it. The first frame it's drawn in has no frame before.
    #[test]
    fn a_cut_sprite_draws_with_its_frame_before() {
        let mut world = World::default();
        let sprite = Sprite {
            cutoff: Some(0.5),
            ..Sprite::default()
        };
        let walker = world.spawn((at_x(0.0, 0.0), sprite));
        let id = world.id(walker).expect("alive").get();
        let mut past = Past::default();
        past.capture(&mut world);
        world
            .get_mut::<Transform>(walker)
            .expect("alive")
            .translation
            .x = 2.0;
        let (scratch, shaders) = (&mut Scratch::default(), &mut Shaders::default());
        let drawn = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let want = |before: Option<CutBefore>, x: f32| {
            let mut want = Draws::default();
            want.draw_scene();
            let cut = iter::once((drawn(x), sprite, id, before));
            want.extend_cut_sprites(&mut Shaders::default(), cut);
            want
        };
        let first = between_ticks(&world, &mut past, 0.25, scratch, shaders);
        assert_eq!(first, want(None, 0.5));
        let second = between_ticks(&world, &mut past, 0.75, scratch, shaders);
        let before = CutBefore {
            transform: drawn(0.5),
            shown: (None, sprite.rect),
        };
        assert_eq!(second, want(Some(before), 1.5));
    }

    /// Roots blended in runs on the job system's threads draw bit for bit like each row's own
    /// blend. This holds on four threads and outside a pool, for 5,000 movers, not a whole number
    /// of runs.
    #[test]
    fn blending_on_threads_draws_each_row_its_own_way() {
        let mut world = World::default();
        let mut movers: Vec<(Entity, Transform)> = (0..5000)
            .map(|i| {
                let at = at_x(i as f32, 0.0);
                (world.spawn((at, Sprite::default())), at)
            })
            .collect();
        let mut past = Past::default();
        past.capture(&mut world);
        for (i, &(entity, _)) in movers.iter().enumerate() {
            let to = world.get_mut::<Transform>(entity).expect("alive");
            to.translation.x += f64::from(1.0 + i as f32 / 1000.0);
        }
        movers.sort_by_key(|&(entity, _)| world.id(entity));
        let mut want = Draws::default();
        want.draw_scene();
        for &(entity, from) in &movers {
            let to = world.get::<Transform>(entity).expect("alive");
            let drawn = interpolation::between(&from, to, 0.3).matrix();
            let id = world.id(entity).expect("alive");
            sprite_of(
                &mut want,
                from_origin(drawn, DVec3::ZERO),
                Sprite::default(),
                id,
            );
        }
        let (scratch, shaders) = (&mut Scratch::default(), &mut Shaders::default());
        let one = between_ticks(&world, &mut past, 0.3, scratch, shaders);
        assert_same_draws(&one, &want, format_args!("outside a pool"));
        let four = jobs::on_threads(4, || {
            let (scratch, shaders) = (&mut Scratch::default(), &mut Shaders::default());
            between_ticks(&world, &mut past, 0.3, scratch, shaders)
        });
        assert_same_draws(&four, &want, format_args!("on four threads"));
    }

    /// A child of a drawless pivot turning a quarter turn a tick draws between ticks on its orbit.
    ///
    /// The orbit is the pivot's blended transform, then the child's own. The child doesn't draw on
    /// the chord between the ticks' places, as blending world matrices would.
    #[test]
    fn children_blend_their_locals_then_compose() {
        let mut world = World::default();
        let pivot = world.spawn(Transform::IDENTITY);
        let local = at_x(1.0, 0.0);
        let child = world.spawn((local, Sprite::default()));
        world.set_parent(child, Some(pivot)).expect("alive");
        let mut past = Past::default();
        past.capture(&mut world);
        let turned = Quat::from_rotation_z(FRAC_PI_2);
        world.get_mut::<Transform>(pivot).expect("alive").rotation = turned;
        let (scratch, shaders) = (&mut Scratch::default(), &mut Shaders::default());
        let draws = between_ticks(&world, &mut past, 0.5, scratch, shaders);
        let halfway = Transform {
            rotation: Quat::IDENTITY.lerp(turned, 0.5),
            ..Transform::IDENTITY
        };
        let mut want = Draws::default();
        want.draw_scene();
        let drawn = halfway.matrix() * local.matrix();
        let id = world.id(child).expect("alive");
        sprite_of(
            &mut want,
            from_origin(drawn, DVec3::ZERO),
            Sprite::default(),
            id,
        );
        assert_eq!(draws, want);
    }

    /// Drawing between ticks keeps the latest tick's order.
    ///
    /// - A sprite whose z passes another's draws over it from the tick that passes it, though
    ///   below on its way. A child does too, and its own transform blends under its parent's.
    /// - What didn't move draws bit for bit as the tick left it, at z -0.0 too. There a lerp of
    ///   equal ends would round or lose the zero's sign.
    /// - A mesh blends like a sprite.
    /// - A kept scratch draws as a fresh one.
    #[test]
    fn blending_keeps_the_order_the_ticks_sorted() {
        let mut shaders = Shaders::default();
        let (triangle, flat) = flat_triangle(&mut shaders);
        let sprite = |n: f32| Sprite {
            color: Vec4::splat(n),
            ..Sprite::default()
        };
        // Places where glam's lerp of equal ends rounds at the fractions drawn, and a turn that
        // glam's normalizing changes.
        let still = Transform {
            translation: DVec3::new(3.7, -1.9, 0.5),
            rotation: Quat::from_xyzw(0.0, 0.0, 0.006_849_946_5, 0.999_976_5),
            scale: Vec3::splat(0.123),
        };
        let signed = Transform {
            translation: DVec3::new(-1.9, 3.7, -0.0),
            rotation: Quat::from_rotation_z(-1.3),
            scale: Vec3::new(0.123, 0.123, 1.0),
        };
        let mut world = World::default();
        let stays = world.spawn((still, sprite(1.0)));
        let zero = world.spawn((signed, sprite(2.0)));
        let passer = world.spawn((at_x(0.0, 0.375), sprite(3.0)));
        let mesh = MeshDraw::new(triangle, flat, Vec4::ONE);
        let meshed = world.spawn((at_x(0.0, 0.9), mesh));
        // Children of a parent that stays put, one passing the other's z.
        let parent = world.spawn(at_x(10.0, 0.0));
        let [passed, passing] = [(0.75, 30.0), (0.6875, 31.0)].map(|(z, n)| {
            let child = world.spawn((at_x(0.0, z), sprite(n)));
            world.set_parent(child, Some(parent)).expect("alive");
            child
        });
        let mut swarm: Vec<(Entity, f32)> = (0..20)
            .map(|i| {
                let i = i as f32;
                (world.spawn((at_x(i, 0.1), sprite(4.0 + i))), i)
            })
            .collect();
        let mut past = Past::default();
        past.capture(&mut world);
        let mut moved = |entity: Entity, to: Transform| {
            *world.get_mut::<Transform>(entity).expect("alive") = to;
        };
        moved(passer, at_x(0.0, 0.625));
        moved(meshed, at_x(4.0, 0.9));
        moved(passing, at_x(0.0, 0.8125));
        for &(entity, i) in &swarm {
            moved(entity, at_x(i + 4.0, 0.1));
        }
        swarm.sort_by_key(|&(entity, _)| world.id(entity));
        // glam's lerp as drawing computes it for what moves: a translation in `f64`.
        let lerp = |from: f32, to: f32, alpha: f32| {
            let (from, to, alpha) = (f64::from(from), f64::from(to), f64::from(alpha));
            from * (1.0 - alpha) + to * alpha
        };
        // At `x` and `z` in `f64`, like a translation drawn on its way.
        let at = |x: f64, z: f64| Transform {
            translation: DVec3::new(x, 0.0, z),
            ..Transform::IDENTITY
        };
        let mut kept = Scratch::default();
        let id = |entity: Entity| world.id(entity).expect("alive");
        for alpha in [0.3, 0.7] {
            // Back to front by the tick's z: the one at -0.0, the swarm at 0.1 in ID order, the
            // still one at 0.5, the passer at 0.625, the children at 0.75 and 0.8125, then the
            // mesh at 0.9.
            let mut want = Draws::default();
            want.draw_scene();
            sprite_of(
                &mut want,
                signed.matrix_from(DVec3::ZERO),
                sprite(2.0),
                id(zero),
            );
            for &(entity, i) in &swarm {
                let drifted = at(lerp(i, i + 4.0, alpha), f64::from(0.1f32));
                sprite_of(
                    &mut want,
                    drifted.matrix_from(DVec3::ZERO),
                    sprite(4.0 + i),
                    id(entity),
                );
            }
            sprite_of(
                &mut want,
                still.matrix_from(DVec3::ZERO),
                sprite(1.0),
                id(stays),
            );
            let passer_at = at(0.0, lerp(0.375, 0.625, alpha));
            sprite_of(
                &mut want,
                passer_at.matrix_from(DVec3::ZERO),
                sprite(3.0),
                id(passer),
            );
            let parent = at_x(10.0, 0.0).matrix();
            let passed_at = parent * at_x(0.0, 0.75).matrix();
            sprite_of(
                &mut want,
                from_origin(passed_at, DVec3::ZERO),
                sprite(30.0),
                id(passed),
            );
            let passing_at = parent * at(0.0, lerp(0.6875, 0.8125, alpha)).matrix();
            sprite_of(
                &mut want,
                from_origin(passing_at, DVec3::ZERO),
                sprite(31.0),
                id(passing),
            );
            let meshed_at = at(lerp(0.0, 4.0, alpha), f64::from(0.9f32));
            want.push_draw(meshed_at.matrix_from(DVec3::ZERO), &mesh, id(meshed).get());
            let draws = between_ticks(&world, &mut past, alpha, &mut kept, &mut shaders);
            assert_same_draws(&draws, &want, format_args!("at {alpha}, a scratch kept"));
            let fresh = &mut Scratch::default();
            let draws = between_ticks(&world, &mut past, alpha, fresh, &mut shaders);
            assert_same_draws(&draws, &want, format_args!("at {alpha}"));
        }
    }

    /// Seen from a tilted view, a floor draws before what stands on it, and billboards draw back
    /// to front along the view, turned to face it.
    #[test]
    fn a_tilted_view_draws_back_to_front_along_it() {
        let facing = Quat::from_rotation_z(FRAC_PI_4) * Quat::from_rotation_x(FRAC_PI_3);
        let mut world = World::default();
        let floor = TileMap {
            tiles: vec!["....".into(); 3],
            legend: vec![crate::Tile::new('.', 0)].into(),
            ..TileMap::default()
        };
        // Turned half a turn, the floor's origin is its corner nearest the view, after every
        // billboard's: its farthest corner draws it first.
        let floor_at = Transform {
            translation: DVec3::new(4.0, -3.0, 0.0),
            rotation: Quat::from_rotation_z(std::f32::consts::PI),
            ..Transform::IDENTITY
        };
        let floor_entity = world.spawn((floor_at, floor.clone()));
        let feet = Billboard {
            pivot: Vec2::new(0.0, -0.5),
        };
        // Spawned front to back, so neither table nor ID order is the draw order.
        let mut standing = Vec::new();
        for (i, [x, y]) in [[3.5, -2.5], [2.0, -1.0], [1.0, -2.5], [0.5, -0.5]]
            .into_iter()
            .enumerate()
        {
            let at = Transform {
                translation: DVec3::new(x, y, 0.0),
                rotation: Quat::from_rotation_z(1.0),
                ..Transform::IDENTITY
            };
            let sprite = Sprite {
                color: Vec4::splat(i as f32),
                ..Sprite::default()
            };
            standing.push((world.spawn((at, sprite, feet)), at, sprite));
        }
        let back = (facing * Vec3::Z).as_dvec3();
        standing.sort_by(|a, b| {
            back.dot(a.1.translation)
                .total_cmp(&back.dot(b.1.translation))
        });
        let mut want = Draws::default();
        want.draw_scene();
        let id = |entity: Entity| world.id(entity).expect("alive").get();
        let at = floor_at.matrix_from(DVec3::ZERO);
        let tiles = tile_map::sprites(&floor, at, (Vec4::ONE, None), 0.0, Window::ALL);
        want.extend_sprites(tiles.map(|(at, sprite, _)| (at, sprite, id(floor_entity))));
        for (entity, at, sprite) in standing {
            let turned = feet.turn(at.matrix_from(DVec3::ZERO), facing);
            sprite_of(&mut want, turned, sprite, world.id(entity).expect("alive"));
        }
        let mut draws = Draws::default();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            facing,
            0,
            &mut draws,
            &mut Shaders::default(),
            &mut Fonts::new(&mut Textures::default()),
            &mut Scratch::default(),
        );
        assert_eq!(draws, want);
    }

    /// A depth's sprites that fill slots on the job system's threads, drawn into draws with room
    /// for fewer, draw those that fit, in ID order, and drop the rest.
    #[test]
    fn sprites_past_the_draws_cap_draw_those_that_fit() {
        let mut world = World::default();
        let mut sprites = Vec::new();
        for i in 0..2 * ROWS + 5 {
            let (at, sprite) = (at_x(i as f32, 0.0), Sprite::default());
            sprites.push((world.spawn((at, sprite)), at, sprite));
        }
        let room = 100;
        let full = gg_renderer::MAX_DRAWS - room;
        let filled = || {
            let mut draws = Draws::default();
            assert_eq!(draws.sprite_slots(full).len(), full);
            draws
        };
        let mut want = filled();
        want.draw_scene();
        sprites.sort_by_key(|&(entity, ..)| world.id(entity));
        for &(entity, at, sprite) in &sprites {
            let id = world.id(entity).expect("alive");
            sprite_of(&mut want, at.matrix_from(DVec3::ZERO), sprite, id);
        }
        let mut draws = filled();
        draw_world(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut Shaders::default(),
            &mut Fonts::new(&mut Textures::default()),
            &mut Scratch::default(),
        );
        assert_eq!(
            (draws.len(), draws.dropped()),
            (full + room, 2 * ROWS + 5 - room)
        );
        assert!(draws == want, "the sprites that fit, in ID order");
    }

    /// A scene of `2 * LINES_CHUNK + 37` belts across three archetypes: mixed item counts, unknown
    /// kinds, empty belts, rotations, tints, optional cut sprites, optional tile light, and
    /// fog-hidden belts.
    fn many_belts_scene(cutoff: Option<f32>, lit: bool) -> World {
        let sprite = |n: f32| Sprite {
            color: Vec4::splat(n),
            ..Sprite::default()
        };
        let mut world = World::seeded(7);
        // As every app's world has: a culled view finds indexed sprites by it.
        world.register::<Sprite>().expect("registered");
        world.spawn(ItemLooks {
            size: 0.25,
            sprites: vec![
                sprite(1.0),
                sprite(2.0),
                Sprite {
                    color: Vec4::splat(3.0),
                    cutoff,
                    ..Sprite::default()
                },
            ],
        });
        if lit {
            let mut rows = vec![".".repeat(30); 20];
            rows[5].replace_range(10..11, "~");
            rows[10].replace_range(5..15, "##########");
            let map = TileMap {
                tiles: rows,
                legend: vec![
                    crate::Tile::new('#', 0).solid(),
                    crate::Tile::new('.', 0),
                    crate::Tile::new('~', 0),
                ]
                .into(),
                ..TileMap::default()
            };
            let light = crate::TileLight {
                tiles: vec![crate::TileShine::new('~', Vec3::new(1.0, 0.4, 0.1), 0.0)],
                sky: Vec3::splat(0.3),
                ..crate::TileLight::default()
            };
            world.spawn((
                Transform::from_translation(DVec3::new(-4.0, 6.0, -1.0)),
                map,
                light,
            ));
        }
        // Fog with no sight so `HideInFog` belts on it draw with `Mat4::ZERO`.
        let fog_map = TileMap {
            tiles: vec![".".repeat(10); 10],
            legend: vec![crate::Tile::new('.', 0)].into(),
            ..TileMap::default()
        };
        world.spawn((
            Transform::from_translation(DVec3::new(-2.0, 4.0, -2.0)),
            fog_map,
            crate::FogOfWar::default(),
        ));
        let count = 2 * LINES_CHUNK + 37;
        for i in 0..count {
            let mut belt = Belt::default();
            if !i.is_multiple_of(13) {
                let items = 3 + (i % 5);
                for k in 0..items {
                    let at = ((k as u32) * 320 + ((i as u32 * 19) % 128)).min(belt.length);
                    // Kind 99 has no look and must be skipped identically by count and fill.
                    let kind = if (i + k).is_multiple_of(7) {
                        99
                    } else {
                        ((i + k) % 3) as u32
                    };
                    let _ = belt.insert(at, kind);
                }
            }
            let (x, y) = if i.is_multiple_of(11) {
                // Outside the test view window.
                (100.0 + i as f64, 100.0)
            } else {
                ((i % 16) as f64 * 1.5 - 3.0, -((i / 16) as f64) * 1.2 + 4.0)
            };
            let transform = Transform {
                translation: DVec3::new(x, y, 0.0),
                rotation: Quat::from_rotation_z((i % 8) as f32 * 0.25),
                scale: Vec3::new(1.0 + (i % 3) as f32 * 0.25, 1.0, 1.0),
            };
            let tint = Tint(Vec4::new(
                0.5 + (i % 5) as f32 * 0.1,
                0.8,
                0.6 + (i % 4) as f32 * 0.1,
                1.0,
            ));
            match i % 4 {
                0 => {
                    world.spawn((transform, belt));
                }
                1 => {
                    world.spawn((transform, belt, tint));
                }
                2 => {
                    world.spawn((transform, belt, Marked));
                }
                _ => {
                    if i < 12 {
                        world.spawn((transform, belt, tint, crate::HideInFog));
                    } else {
                        world.spawn((transform, belt, tint, Marked));
                    }
                }
            }
        }
        world
    }

    /// Parallel lines' items drawing matches the sequential loop bit for bit across view culling,
    /// tile lighting, tints, fog-hidden belts, unknown kinds, and multi-table ID ordering.
    #[test]
    fn parallel_line_items_match_sequential_under_culling_and_lighting() {
        let world = many_belts_scene(None, true);
        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let run = |view: Option<[Vec2; 2]>, sequential: bool| {
            let mut draws = Draws::default();
            let mut scratch = Scratch {
                view,
                lines_sequential: sequential,
                ..Scratch::default()
            };
            draw_world(
                &world,
                &past,
                &placed,
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                &mut Shaders::default(),
                &mut Fonts::new(&mut Textures::default()),
                &mut scratch,
            );
            (draws, scratch.line_offsets.capacity())
        };
        for view in [None, Some([Vec2::new(-1.0, -8.0), Vec2::new(18.0, 3.0)])] {
            let (seq, seq_cap) = run(view, true);
            assert_eq!(seq_cap, 0, "sequential does not use line_offsets");
            assert!(seq.len() > 200, "drew {} quads", seq.len());
            let (par_one, par_cap) = run(view, false);
            assert!(par_cap > 2 * LINES_CHUNK, "parallel path ran");
            assert_same_draws(&par_one, &seq, format_args!("outside pool, view={view:?}"));
            let (par_four, _) = jobs::on_threads(4, || run(view, false));
            assert_same_draws(&par_four, &seq, format_args!("4 threads, view={view:?}"));
        }
    }

    /// Parallel lines' items past `MAX_DRAWS` draw the exact prefix that fits, including mid-belt
    /// truncation and zero remaining room, matching the sequential loop bit for bit.
    #[test]
    fn parallel_line_items_past_the_draws_cap_match_sequential() {
        let world = many_belts_scene(None, false);
        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        for room in [137usize, 0] {
            let full = gg_renderer::MAX_DRAWS - room;
            let run = |sequential: bool| {
                let mut draws = Draws::default();
                assert_eq!(draws.sprite_slots(full).len(), full);
                let mut scratch = Scratch {
                    lines_sequential: sequential,
                    ..Scratch::default()
                };
                draw_world(
                    &world,
                    &past,
                    &placed,
                    (1.0, DVec3::ZERO),
                    None,
                    Quat::IDENTITY,
                    0,
                    &mut draws,
                    &mut Shaders::default(),
                    &mut Fonts::new(&mut Textures::default()),
                    &mut scratch,
                );
                draws
            };
            let want = run(true);
            let par = jobs::on_threads(4, || run(false));
            assert_eq!(par.len(), full + room, "room={room}");
            assert_eq!(par.dropped(), want.dropped(), "room={room} dropped count");
            assert!(par.dropped() > 0, "room={room} truncated");
            assert_same_draws(&par, &want, format_args!("room={room} exact parity"));
        }
    }

    /// Lines whose [`ItemLooks`] contains any sprite with a cutoff fall back to the sequential
    /// path and route cut items into the opaque cut pass identically.
    #[test]
    fn line_items_with_cutoff_fall_back_to_sequential_cut_pass() {
        let world = many_belts_scene(Some(0.5), false);
        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let run = |sequential: bool| {
            let mut draws = Draws::default();
            let mut scratch = Scratch {
                lines_sequential: sequential,
                ..Scratch::default()
            };
            draw_world(
                &world,
                &past,
                &placed,
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                &mut Shaders::default(),
                &mut Fonts::new(&mut Textures::default()),
                &mut scratch,
            );
            (draws, scratch.line_offsets.capacity())
        };
        let (want, _) = run(true);
        let (got, cap) = jobs::on_threads(4, || run(false));
        assert_eq!(cap, 0, "cutoff forces sequential fallback");
        assert_same_draws(&got, &want, format_args!("cut sprites"));
    }

    /// Steady-state frames on the parallel lines' items path (`>= 2 * LINES_CHUNK` belts) allocate
    /// nothing and keep every scratch buffer's address and capacity unchanged.
    #[test]
    fn parallel_line_items_steady_state_allocates_nothing() {
        let world = many_belts_scene(None, false);
        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let mut shaders = Shaders::default();
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let mut frame = |draws: &mut Draws, scratch: &mut Scratch| {
            draws.clear();
            draw_world(
                &world,
                &past,
                &placed,
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                draws,
                &mut shaders,
                &mut fonts,
                scratch,
            );
        };
        for view in [None, Some([Vec2::new(-1.0, -8.0), Vec2::new(18.0, 3.0)])] {
            let mut draws = Draws::default();
            let mut scratch = Scratch {
                view,
                ..Scratch::default()
            };
            // Warm up scratch and draws buffers.
            for _ in 0..2 {
                frame(&mut draws, &mut scratch);
            }
            assert!(
                scratch.line_offsets.capacity() > 2 * LINES_CHUNK,
                "parallel path ran, view={view:?}"
            );
            let before = held(&scratch);
            let (allocated, ()) = crate::allocations::counted(|| {
                for _ in 0..10 {
                    frame(&mut draws, &mut scratch);
                }
            });
            assert_eq!(
                allocated, 0,
                "steady-state parallel draw_items allocates 0, view={view:?}"
            );
            assert_eq!(
                held(&scratch),
                before,
                "scratch buffers unchanged, view={view:?}"
            );
        }
    }

    #[test]
    fn radix_sort_matches_comparison_sort_across_edge_floats() {
        let edge_floats = [
            f64::from_bits(0xffff_ffff_ffff_ffff), // -NaN max payload
            -f64::NAN,
            f64::from_bits(0xfff0_0000_0000_0001), // -sNaN
            f64::NEG_INFINITY,
            -f64::MAX,
            -1e100,
            -1.0,
            -f64::MIN_POSITIVE,
            f64::from_bits(0x8000_0000_0000_0001), // -min subnormal
            -0.0,
            0.0,
            f64::from_bits(0x0000_0000_0000_0001), // +min subnormal
            f64::MIN_POSITIVE,
            1e-9,
            0.1,
            1.0,
            1e100,
            f64::MAX,
            f64::INFINITY,
            f64::from_bits(0x7ff0_0000_0000_0001), // +sNaN
            f64::NAN,
            f64::from_bits(0x7fff_ffff_ffff_ffff), // +NaN max payload
        ];
        // Verify `sortable_f64` order matches `f64::total_cmp` for every ordered pair.
        for &a in &edge_floats {
            for &b in &edge_floats {
                assert_eq!(sortable_f64(a).cmp(&sortable_f64(b)), a.total_cmp(&b));
            }
        }

        let kinds = [
            Kind::Tiles,
            Kind::TileWorld,
            Kind::Sand,
            Kind::Sprite,
            Kind::Items,
            Kind::Circle,
            Kind::Text,
            Kind::Mesh,
            Kind::Particles,
        ];
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next_u64 = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };

        let mut seg_buf = Vec::new();
        for case in 0..4 {
            let len = 256usize;
            let mut segs: Vec<Segment> = (0..len)
                .map(|i| {
                    let (z, kind) = match case {
                        // Mixed edge floats + mixed kinds
                        0 => (
                            edge_floats[(next_u64() as usize) % edge_floats.len()],
                            kinds[(next_u64() as usize) % kinds.len()],
                        ),
                        // Uniform z, varied kinds (tests kind-only pass)
                        1 => (0.25, kinds[(len - 1 - i) % kinds.len()]),
                        // Uniform kind, varied edge + random floats
                        2 => (
                            if i.is_multiple_of(3) {
                                edge_floats[i % edge_floats.len()]
                            } else {
                                f64::from_bits(next_u64())
                            },
                            Kind::Sprite,
                        ),
                        // Already sorted
                        _ => (
                            edge_floats[i * edge_floats.len() / len],
                            kinds[i * kinds.len() / len],
                        ),
                    };
                    Segment {
                        z,
                        order: i as u32,
                        kind,
                        table: (i % 7) as u32,
                        start: i as u32,
                        end: i as u32 + 1,
                        by: By::Roots,
                        repeat: Vec2::ZERO,
                    }
                })
                .collect();
            let mut expected = segs.clone();
            expected.sort_unstable_by(|a, b| {
                a.z.total_cmp(&b.z)
                    .then(a.kind.cmp(&b.kind))
                    .then(a.order.cmp(&b.order))
            });
            radix_sort_segments(&mut segs, &mut seg_buf);
            assert!(segs == expected, "segment sort mismatch in case {case}");
        }

        // Item radix sort across small (< threshold), large random, sequential (uniform high bytes),
        // edge IDs, and already-sorted inputs.
        let mut item_buf = Vec::new();
        for len in [12usize, 300] {
            for mode in 0..4 {
                let mut items: Vec<Item> = (0..len)
                    .map(|i| {
                        let raw = match mode {
                            0 => next_u64().max(1),
                            1 => (len - i) as u64,
                            2 => match i {
                                0 => u64::MAX,
                                1 => 1,
                                2 => 1u64 << 63,
                                3 => (1u64 << 63) - 1,
                                _ => (next_u64() & 0xffff_0000_00ff).max(1),
                            },
                            _ => (i + 1) as u64,
                        };
                        Item {
                            id: EntityId::new(raw).expect("non-zero"),
                            segment: (i % 5) as u32,
                            row: i as u32,
                        }
                    })
                    .collect();
                let mut expected = items.clone();
                expected.sort_unstable_by_key(|item| item.id);
                radix_sort_items(&mut items, &mut item_buf);
                let got_ids: Vec<EntityId> = items.iter().map(|i| i.id).collect();
                let want_ids: Vec<EntityId> = expected.iter().map(|i| i.id).collect();
                assert_eq!(got_ids, want_ids, "item sort len={len} mode={mode}");
            }
        }

        // Warm buffers allocate nothing on subsequent sorts.
        let mut segs: Vec<Segment> = (0..128)
            .map(|i| Segment {
                z: edge_floats[(127 - i) % edge_floats.len()],
                order: i as u32,
                kind: kinds[i % kinds.len()],
                table: 0,
                start: i as u32,
                end: i as u32 + 1,
                by: By::Roots,
                repeat: Vec2::ZERO,
            })
            .collect();
        let mut items: Vec<Item> = (0..128)
            .map(|i| Item {
                id: EntityId::new(next_u64().max(1)).expect("non-zero"),
                segment: 0,
                row: i as u32,
            })
            .collect();
        let (allocated, ()) = crate::allocations::counted(|| {
            radix_sort_segments(&mut segs, &mut seg_buf);
            radix_sort_items(&mut items, &mut item_buf);
        });
        assert_eq!(allocated, 0, "radix sorts allocate nothing once warm");
    }

    /// Sprites of a trimmed sheet draw their boxes alike placed by the GPU, drawn here where the view
    /// sees them, and drawn without a view, on threads and one by one. Frames after the first
    /// allocate nothing.
    #[test]
    fn a_trimmed_sheets_sprites_draw_alike_by_every_path() {
        let mut textures = Textures::default();
        let sheet = textures.add("sheet", [32, 24], &[0; 32 * 24 * 4], Mipmaps::None);
        let sheet = sheet.expect("a texture");
        // Two cells of 16 pixels, 2 round each: a box in the first, and the second whole.
        let cells =
            SheetCells::from_parts([[40, 20], [16, 16]], (2, 2), (None, 1.0), [0.0; 2], &[]);
        let boxes = vec![[4, 6, 6, 4, 1, 1], [0, 0, 16, 16, 10, 4]];
        let cells = cells.with_packed("sheet", Some(([32, 24], boxes)));
        let described = Described::new(cells.expect("good boxes"), None, None);
        // The sprites that take a path of their own: one that snaps, and one of both cells.
        let make = |odd: bool| {
            let mut world = World::seeded(31);
            (world.assets_mut()).add_texture(sheet, "sheet.png".into(), "sheet".into());
            world.assets_mut().set_sheet(sheet, Some(described.clone()));
            for i in 0..2 * ROWS + 17 {
                let at = Transform {
                    scale: Vec3::new(1.5, 2.0, 1.0),
                    rotation: Quat::from_rotation_z(i as f32 * 0.1),
                    ..at_x((i % 40) as f32 * 0.5, (i / 40) as f32)
                };
                let [first, second] = [0, 1].map(|cell| described.cells.rect(cell));
                let flipped = [
                    Vec2::new(first[1].x, first[0].y),
                    Vec2::new(first[0].x, first[1].y),
                ];
                let inside = [first[0].lerp(first[1], 0.4), first[0].lerp(first[1], 0.6)];
                let rect = match i % 5 {
                    _ if odd && i == 300 => [Vec2::ZERO, Vec2::ONE],
                    0 | 1 => first,
                    2 => flipped,
                    3 => second,
                    _ => inside,
                };
                world.spawn((
                    at,
                    Sprite {
                        texture: Some(sheet),
                        rect,
                        snap: odd && i == 200,
                        ..Sprite::default()
                    },
                ));
            }
            world
        };
        let view = Some([Vec2::splat(-500.0), Vec2::splat(500.0)]);
        for odd in [false, true] {
            let world = make(odd);
            let past = Past::default();
            let placed = Placements::of(&world, &past, 1.0);
            let mut fonts = Fonts::new(&mut textures);
            let mut shaders = Shaders::default();
            shaders.add_engine("sprite kept").expect("an engine shader");
            let mut frame = |draws: &mut Draws, scratch: &mut Scratch| {
                draws.clear();
                let seen = (1.0, DVec3::ZERO);
                draw_world(
                    &world,
                    &past,
                    &placed,
                    seen,
                    None,
                    Quat::IDENTITY,
                    0,
                    draws,
                    &mut shaders,
                    &mut fonts,
                    scratch,
                );
            };
            let [on_gpu, here, unculled] =
                [(view, false), (view, true), (None, true)].map(|(view, quads_drawn)| {
                    let mut scratch = Scratch {
                        view,
                        quads_drawn,
                        ..Scratch::default()
                    };
                    let mut draws = Draws::default();
                    for _ in 0..3 {
                        frame(&mut draws, &mut scratch);
                    }
                    let (allocated, ()) = crate::allocations::counted(|| {
                        frame(&mut draws, &mut scratch);
                    });
                    assert_eq!(allocated, 0, "culled {view:?}, drawn here {quads_drawn}");
                    draws.with_kept_drawn(&scratch.kept_sprites)
                });
            assert_eq!(here.len(), 2 * ROWS + 17 + usize::from(odd));
            for (drawn, name) in [(on_gpu, "on the GPU"), (unculled, "without a view")] {
                assert_eq!(drawn.len(), here.len(), "{name}");
                for (a, b) in drawn.transforms().iter().zip(here.transforms()) {
                    assert!(a.abs_diff_eq(*b, 1e-5), "{name}: {a} {b}");
                }
                let again = here.with_kept_drawn(&KeptSprites::default());
                assert!(drawn.same_except_transforms(again), "{name}");
            }
            // 6 by 4 pixels of 16.
            let boxed = |at: &Mat4| (at.x_axis.length() - 1.5 * 6.0 / 16.0).abs() < 0.01;
            let boxed = here.transforms().iter().filter(|at| boxed(at)).count();
            assert!(boxed > ROWS, "{boxed} draw their box");
        }
    }

    #[test]
    fn id_sorted_direct_and_all_placed_sprite_paths_match_general_path() {
        let view = Some([Vec2::splat(-500.0), Vec2::splat(500.0)]);
        let render = |world: &World,
                      past: &Past,
                      alpha: f32,
                      view: Option<[Vec2; 2]>,
                      quads_drawn: bool,
                      scratch: &mut Scratch|
         -> Draws {
            scratch.view = view;
            scratch.quads_drawn = quads_drawn;
            scratch.cut_history = Default::default();
            let mut draws = Draws::default();
            let mut shaders = Shaders::default();
            shaders.add_engine("sprite kept").expect("an engine shader");
            draw_world(
                world,
                past,
                &Placements::of(world, past, alpha),
                (alpha, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                &mut shaders,
                &mut Fonts::new(&mut Textures::default()),
                scratch,
            );
            draws
        };

        // Helper: load a canonical scene so the sprite table is `is_id_sorted() == true`.
        let make_sorted_world = |count: usize, alternating_z: bool, with_cut: bool| -> World {
            let mut src = World::seeded(91);
            let mut roots = Vec::with_capacity(count);
            for i in 0..count {
                let z = if alternating_z && !i.is_multiple_of(2) {
                    0.2
                } else {
                    0.1
                };
                let at = Transform::from_translation(DVec3::new(
                    (i % 64) as f64 * 0.5,
                    (i / 64) as f64 * 0.5,
                    z,
                ));
                let sprite = Sprite {
                    color: Vec4::new((i % 17) as f32 / 17.0, 0.5, 0.75, 1.0),
                    cutoff: (with_cut && i % 511 == 13).then_some(0.5),
                    ..Sprite::default()
                };
                roots.push(src.spawn((at, sprite)));
            }
            let text = src.save_scene(&roots).expect("saved");
            let mut dst = World::seeded(92);
            dst.register::<Transform>().expect("registered");
            dst.register::<Sprite>().expect("registered");
            dst.load_scene(&text).expect("loaded");
            assert!(dst.tables().iter().all(Table::is_id_sorted));
            dst
        };

        // 1. Large single-segment sorted sprite table (`>= 2 * ROWS`) + alternating multi-segment +
        //    mixed cut sprites: verify Direct GPU-placed, Direct culled CPU, and Direct unculled
        //    parallel paths all match an identical unsorted general-path world bit for bit.
        for (count, alternating_z, with_cut) in [
            (2 * ROWS + 17, false, false),
            (300, true, false),
            (2 * ROWS + 17, false, true),
        ] {
            let world = make_sorted_world(count, alternating_z, with_cut);
            let past = Past::default();

            let mut scratch_gpu = Scratch::default();
            let draws_gpu = render(&world, &past, 1.0, view, false, &mut scratch_gpu);
            assert!(
                scratch_gpu.items.is_empty(),
                "sorted sprite table uses Direct path without populating Scratch::items"
            );
            let t_idx = world
                .tables()
                .iter()
                .position(|t| t.entities().len() == count)
                .expect("sprite table");
            assert_eq!(
                scratch_gpu.chunks.tables[t_idx].all_placed, !with_cut,
                "all_placed tracks absence of cut sprites"
            );

            let mut scratch_cpu = Scratch::default();
            let draws_cpu = render(&world, &past, 1.0, view, true, &mut scratch_cpu);
            assert!(scratch_cpu.items.is_empty());

            let mut scratch_unculled = Scratch::default();
            let draws_unculled = render(&world, &past, 1.0, None, true, &mut scratch_unculled);
            assert!(scratch_unculled.items.is_empty());

            let expanded = draws_gpu.with_kept_drawn(&scratch_gpu.kept_sprites);
            assert_same_draws(
                &expanded,
                &draws_cpu,
                format_args!(
                    "GPU-placed Direct matches CPU culled Direct (count={count}, alt={alternating_z}, cut={with_cut})"
                ),
            );
            assert_same_draws(
                &draws_cpu,
                &draws_unculled,
                format_args!(
                    "CPU culled Direct matches unculled Direct (count={count}, alt={alternating_z}, cut={with_cut})"
                ),
            );

            // Build an identical world whose sprite table is unsorted (`!is_id_sorted()`) so it
            // takes the `GroupSource::Items` path, and verify bit-for-bit parity.
            let mut unsorted = world.clone();
            let first = world.tables()[t_idx].entities()[0];
            let first_scene = world.save_scene(&[first]).expect("saved");
            unsorted.despawn(first).expect("alive");
            unsorted.load_scene(&first_scene).expect("loaded");
            let u_idx = unsorted
                .tables()
                .iter()
                .position(|t| t.entities().len() == count)
                .expect("unsorted sprite table");
            assert!(!unsorted.tables()[u_idx].is_id_sorted());

            let mut scratch_u_gpu = Scratch::default();
            let draws_u_gpu = render(&unsorted, &past, 1.0, view, false, &mut scratch_u_gpu);
            assert!(!scratch_u_gpu.items.is_empty());
            assert_eq!(scratch_u_gpu.chunks.tables[u_idx].all_placed, !with_cut);
            let expanded_u = draws_u_gpu.with_kept_drawn(&scratch_u_gpu.kept_sprites);
            assert_same_draws(
                &expanded,
                &expanded_u,
                format_args!(
                    "Direct GPU matches Items all_placed GPU (count={count}, alt={alternating_z}, cut={with_cut})"
                ),
            );

            let mut scratch_u_cpu = Scratch::default();
            let draws_u_cpu = render(&unsorted, &past, 1.0, view, true, &mut scratch_u_cpu);
            assert_same_draws(
                &draws_cpu,
                &draws_u_cpu,
                format_args!(
                    "Direct CPU matches Items CPU (count={count}, alt={alternating_z}, cut={with_cut})"
                ),
            );
        }

        // 2. Multi-table `GroupSource::Items` with `all_placed == true` across two sprite tables at
        //    one z matches `quads_drawn == true` bit for bit, and allocates 0 in steady state.
        let mut multi = World::seeded(94);
        for i in 0..120u32 {
            let at = Transform::from_translation(DVec3::new(f64::from(i) * 0.5, 0.0, 0.1));
            let sprite = Sprite {
                color: Vec4::new(0.2, (i % 10) as f32 * 0.1, 0.8, 1.0),
                ..Sprite::default()
            };
            if i.is_multiple_of(2) {
                multi.spawn((at, sprite));
            } else {
                multi.spawn((at, sprite, Marked));
            }
        }
        let past = Past::default();
        let mut scratch_gpu = Scratch::default();
        let mut scratch_cpu = Scratch::default();
        let draws_gpu = render(&multi, &past, 1.0, view, false, &mut scratch_gpu);
        let draws_cpu = render(&multi, &past, 1.0, view, true, &mut scratch_cpu);
        assert_same_draws(
            &draws_gpu.with_kept_drawn(&scratch_gpu.kept_sprites),
            &draws_cpu,
            format_args!("multi-table Items all_placed GPU matches CPU"),
        );

        // Steady-state zero allocations on Direct GPU-placed path.
        let world = make_sorted_world(200, false, false);
        let mut scratch = Scratch::default();
        let mut draws = Draws::default();
        let mut shaders = Shaders::default();
        shaders.add_engine("sprite kept").expect("an engine shader");
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let placed = Placements::of(&world, &past, 1.0);
        scratch.view = view;
        for _ in 0..2 {
            draws.clear();
            draw_world(
                &world,
                &past,
                &placed,
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                &mut shaders,
                &mut fonts,
                &mut scratch,
            );
        }
        let before = held(&scratch);
        let (allocated, ()) = crate::allocations::counted(|| {
            for _ in 0..10 {
                draws.clear();
                draw_world(
                    &world,
                    &past,
                    &placed,
                    (1.0, DVec3::ZERO),
                    None,
                    Quat::IDENTITY,
                    0,
                    &mut draws,
                    &mut shaders,
                    &mut fonts,
                    &mut scratch,
                );
            }
        });
        assert_eq!(allocated, 0, "steady-state Direct draw allocates 0");
        assert_eq!(held(&scratch), before, "scratch buffers unchanged");
    }
}
