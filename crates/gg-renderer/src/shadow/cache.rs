//! Shadow maps kept from frame to frame, and the tiles of each that a frame draws.
//!
//! A cascade has two maps. Its still map holds the depths of what holds still, and lasts as long
//! as those do. Its moving map holds the still map's tiles with what moves drawn over them, and
//! the view reads it while anything moves over what the still map holds ([`Moving`]). So a caster
//! that moves costs a copy of the tiles under it and its own draws, and the still map stays.
//!
//! A cascade's box moves by whole tiles of a grid of texels fixed in the light's space
//! ([`Cascades`]). So a texel's depth stays right until what casts over it changes. Each map is
//! kept and addressed round its edges: the grid's texel `g` is at `(g - base) mod size`, across
//! and down. As the box moves, the tiles entering it take the place of those leaving, and none is
//! copied. A cascade's two maps are addressed alike.
//!
//! A map is [`TILES`] tiles a side. A frame draws nothing of a still map that holds every tile
//! the view reads its shadows from ([`Cascades::needed`]). Otherwise it draws the tiles within a
//! tile of those that the map doesn't hold ([`Redraw`]). So a view that moves draws a map once per
//! tile's width it moves by, not every frame. A tile stops holding its texels when:
//!
//! - the box moves and the tile enters it;
//! - something that holds still over the tile comes or goes;
//! - the box leaves the depths the map keeps.
//!
//! A map keeps the depths between two light-space Zs, set when all of it is drawn: [`FAR`] radii
//! past its sphere's far side to [`NEAR`] past its near side. So the box moves along the light
//! without a redraw.
//!
//! Kept tiles are drawn with every caster over them, not only those inside the view's outline, so
//! each stays right as the view turns. A map drawn [afresh](Redraw::Fresh) is drawn as a renderer
//! without a cache draws it, with what moves and what holds still, and holds nothing after.

use gg_core::math::{Mat4, Vec4};

use super::{CASCADES, Cascades, MAPS, Place};

/// Tiles across and down a kept map: `TILES` in `shaders/culling.slang`.
///
/// A row of tiles is a word's bits, the first tile the lowest. So a stretch of tiles that passes
/// the map's edge and comes round is a rotation.
pub(crate) const TILES: usize = 32;

/// A map's tiles, a word a row, the first row first.
pub(crate) type Tiles = [u32; TILES];

/// How far past its sphere's far side a kept map's depths go, in radii.
///
/// The view turning on the spot moves a cascade's sphere up to twice its center's distance ahead
/// along the light, which is under 2 radii. Casters between the sphere and there are drawn too,
/// though they shadow nothing the view sees.
const FAR: f32 = 2.0;

/// How far past its sphere's near side a kept map's depths go, in radii. Casters nearer the light
/// cast from there, with their depth clamped, so more costs only depth precision: 24 bits over 10
/// radii leave a 4,096-texel map 800 steps a texel.
const NEAR: f32 = 6.0;

/// The light-space Z at depth 0 and at depth 1 of a map drawn whole or afresh round `sphere`.
pub(super) fn depths(sphere: Vec4) -> [f32; 2] {
    [
        sphere.z - (1.0 + FAR) * sphere.w,
        sphere.z + (1.0 + NEAR) * sphere.w,
    ]
}

/// The casters that changed since the frame the maps hold, and those that move, as world
/// spheres: center and radius.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Moved<'a> {
    /// Round what holds still and came or went.
    pub(crate) still: &'a [Vec4],
    /// Round what holds still and the view now draws at another level of detail, which the
    /// cascades' maps draw it at too. The lamps' pick levels of their own ([`crate::lamps`]).
    pub(crate) levels: &'a [Vec4],
    /// Whether what holds still may have changed level anywhere: `levels` had no room.
    pub(crate) every_level: bool,
    /// Round what moves and came, went or moved: where it was and where it is.
    pub(crate) moved: &'a [Vec4],
    /// Round all that moves.
    pub(crate) movers: &'a [Vec4],
}

/// What a frame does with a cascade's two maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) still: Redraw,
    /// What it does with the moving map, which the view then reads. `None` where nothing moves
    /// over a tile the still map holds: the view reads the still map.
    pub(crate) moving: Option<Moving>,
}

impl Step {
    /// Draws the still map afresh, which the view reads.
    const FRESH: Self = Self {
        still: Redraw::Fresh,
        moving: None,
    };

    /// Leaves both maps as they are.
    const HOLD: Self = Self {
        still: Redraw::Hold,
        moving: None,
    };
}

/// What a frame does with a cascade's still map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Redraw {
    /// Nothing: the map holds every tile the view needs.
    Hold,
    /// Clears the map and draws what casts inside the view's outline
    /// ([`Cascades::casters`]), moving or still, with the box at the map's first texel. Past the
    /// cascades, only what holds still, if the frame can tell. The map holds nothing after: the
    /// frame drew it from something the frames before didn't.
    Fresh,
    /// Clears the map and draws what holds still over these tiles, all the view needs and those
    /// within a tile of them, with the box at the map's first texel.
    Whole(Tiles),
    /// Draws what holds still over these tiles into a scratch map, the box at its first texel,
    /// and copies the tiles' texels from it ([`copies`]). The rest of the map stays.
    Part(Tiles),
}

/// What a frame does with a cascade's moving map, once its still map is drawn.
///
/// The map's other tiles stay: each that the still map holds is that map's, with what moves over
/// it as the frames before drew it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Moving {
    /// The tiles it copies from the still map ([`rects`]).
    pub(crate) copied: Tiles,
    /// The tiles among them that it then draws what moves over ([`pieces`]).
    pub(crate) drawn: Tiles,
}

/// What a renderer's shadow maps hold, from frame to frame.
#[derive(Default)]
pub(crate) struct Cache {
    /// What the maps hold: `None` before any frame drew them, and once forgotten.
    kept: Option<Frame>,
    /// What they hold once the frame last planned is submitted.
    planned: Option<Frame>,
}

/// What the maps hold after a frame.
#[derive(Clone, Copy, Debug)]
struct Frame {
    /// What every map was drawn from: [`Cascades`]' fields of these names.
    light_from_world: Mat4,
    map_size: u32,
    least: f32,
    maps: [Kept; MAPS],
}

/// What a cascade's maps hold.
#[derive(Clone, Copy, Debug)]
struct Kept {
    /// Its sphere's radius, which sizes its texels.
    radius: f32,
    /// The tiles of the still map whose texels in the box hold the depth of everything that
    /// holds still over them.
    held: Tiles,
    /// Whether the moving map holds each of those tiles too, with what moves drawn over it.
    moving: bool,
    /// The box's first texel in the grid.
    at: [i64; 2],
    /// The grid's texel at the map's first texel.
    base: [i64; 2],
    /// The light-space Z at depth 0 and at depth 1.
    depth: [f32; 2],
}

impl Cache {
    /// Plans the next frame's maps: what the frame does with each cascade's, nearest first.
    ///
    /// It places each of `cascades`' boxes in its maps. `moved` holds what casts and changed since
    /// the frame the maps hold, and what moves. `None` says anything may have changed, as when a
    /// mesh arrives.
    ///
    /// Every still map is drawn [afresh](Redraw::Fresh) if anything may have changed, or if the
    /// light, the maps' size or the least caster differs from the frame the maps hold. A cascade
    /// whose sphere's radius differs is drawn afresh too.
    ///
    /// The map past the cascades has no moving map: what moves casts nothing there. Nor is it drawn
    /// again for a new level of detail, which moves a surface by less than one of its texels.
    ///
    /// The maps hold what this plans only once [`Cache::commit`] says the frame was submitted.
    pub(crate) fn plan(
        &mut self,
        cascades: &mut Cascades,
        moved: Option<Moved<'_>>,
    ) -> [Step; MAPS] {
        let _zone = gg_core::zone!();
        let same = |kept: &&Frame| {
            kept.light_from_world == cascades.light_from_world
                && kept.map_size == cascades.map_size
                && kept.least == cascades.least
        };
        let moved = moved.filter(|moved| !moved.every_level);
        let kept = self.kept.as_ref().filter(same).zip(moved);
        let mut steps = [Step::FRESH; MAPS];
        steps[cascades.maps..].fill(Step::HOLD);
        let mut maps: [Kept; MAPS] = std::array::from_fn(|i| Kept::fresh(cascades, i));
        cascades.placed = cascades.spheres.map(Place::first);
        if let Some((kept, moved)) = kept {
            for i in 0..cascades.maps {
                let past = i >= CASCADES;
                let levels = if past { &[] } else { moved.levels };
                let (still, map, place) = kept.maps[i].next(cascades, i, [moved.still, levels]);
                let (moving, map) = if past {
                    (None, map)
                } else {
                    map.over(cascades, i, place, still, &moved)
                };
                steps[i] = Step { still, moving };
                (maps[i], cascades.placed[i]) = (map, place);
            }
        }
        self.planned = Some(Frame {
            light_from_world: cascades.light_from_world,
            map_size: cascades.map_size,
            least: cascades.least,
            maps,
        });
        steps
    }

    /// Notes that the frame last planned was submitted, so the maps hold what it planned.
    pub(crate) fn commit(&mut self) {
        if let Some(planned) = self.planned.take() {
            self.kept = Some(planned);
        }
    }

    /// Notes that the maps hold nothing, as when they're made anew or a frame's shadows went
    /// undrawn. The next frame draws each afresh.
    pub(crate) fn forget(&mut self) {
        (self.kept, self.planned) = (None, None);
    }
}

impl Kept {
    /// A still map drawn afresh for cascade `i` of `cascades`: it holds no tile.
    fn fresh(cascades: &Cascades, i: usize) -> Self {
        Self {
            radius: cascades.spheres[i].w,
            held: [0; TILES],
            moving: false,
            at: cascades.at[i],
            base: cascades.at[i],
            depth: [0.0; 2],
        }
    }

    /// What the next frame does with the still map for cascade `i` of `cascades`, what the map
    /// holds after, and where the frame places the box in it. `moved` is [`Moved::still`] and
    /// [`Moved::levels`].
    fn next(&self, cascades: &Cascades, i: usize, moved: [&[Vec4]; 2]) -> (Redraw, Self, Place) {
        let sphere = cascades.spheres[i];
        let (size, at) = (i64::from(cascades.map_size), cascades.at[i]);
        if self.radius != sphere.w {
            let place = Place::first(sphere);
            return (Redraw::Fresh, Self::fresh(cascades, i), place);
        }
        let origin_of =
            |at: [i64; 2]| [0, 1].map(|axis| (at[axis] - self.base[axis]).rem_euclid(size) as u32);
        let (was, origin) = (origin_of(self.at), origin_of(at));
        let by = [at[0] - self.at[0], at[1] - self.at[1]];
        let [far, near] = self.depth;
        let within = far <= sphere.z - sphere.w && sphere.z + sphere.w <= near;
        let mut held = self.held;
        if !within || by.iter().any(|by| by.abs() >= size) {
            held = [0; TILES];
        } else {
            let tile = cascades.map_size / TILES as u32;
            let every = [0, TILES as u32 - 1];
            for axis in 0..2 {
                let entering = by[axis].unsigned_abs() as u32;
                if entering == 0 {
                    continue;
                }
                // The texels entering take the map's texels from the box's old first texel up to
                // its new one. Going back, they take those from its new first up to its old.
                let first = if by[axis] > 0 {
                    was[axis]
                } else {
                    origin[axis]
                };
                let tiles = [first / tile, (first + entering - 1) / tile];
                let (across, down) = if axis == 0 {
                    (tiles, every)
                } else {
                    (every, tiles)
                };
                take(&mut held, [[across[0], down[0]], [across[1], down[1]]]);
            }
        }
        for &caster in moved.into_iter().flatten() {
            if let Some(tiles) = cascades.tiles_under(i, origin, far, caster) {
                take(&mut held, tiles);
            }
        }
        let missing =
            |needed: &Tiles| -> Tiles { std::array::from_fn(|row| needed[row] & !held[row]) };
        let kept = Place {
            origin,
            depth: self.depth,
        };
        if count(&missing(&cascades.needed(i, origin, 0))) == 0 {
            return (Redraw::Hold, Self { held, at, ..*self }, kept);
        }
        // A frame that draws a map draws a tile's width past what the view needs. So the view
        // moves that far before the map is drawn again.
        let beside = cascades.map_size / TILES as u32;
        let needed = cascades.needed(i, origin, beside);
        let missing = missing(&needed);
        // Drawing most of what's needed into the scratch map and copying it costs more than
        // drawing all of it into the map.
        if 4 * count(&missing) >= 3 * count(&needed) {
            let place = Place::first(sphere);
            let needed = cascades.needed(i, [0; 2], beside);
            let whole = Self {
                radius: sphere.w,
                held: needed,
                at,
                base: at,
                depth: place.depth,
                ..*self
            };
            return (Redraw::Whole(needed), whole, place);
        }
        let held = std::array::from_fn(|row| held[row] | missing[row]);
        (Redraw::Part(missing), Self { held, at, ..*self }, kept)
    }

    /// What the next frame does with the moving map for cascade `i` of `cascades`, once its
    /// `still` step leaves the still map holding what `self` does, placed at `place`. Returns the
    /// maps with what the moving map holds after.
    fn over(
        self,
        cascades: &Cascades,
        i: usize,
        place: Place,
        still: Redraw,
        moved: &Moved<'_>,
    ) -> (Option<Moving>, Self) {
        let none = (
            None,
            Self {
                moving: false,
                ..self
            },
        );
        // The tiles of the still map that the moving map lacks: all it holds, or those this
        // frame draws. A map drawn whole is placed anew, so the moving map is too.
        let (held, drawn) = match still {
            Redraw::Fresh => return none,
            Redraw::Whole(_) => (false, self.held),
            Redraw::Hold => (self.moving, [0; TILES]),
            Redraw::Part(tiles) => (self.moving, tiles),
        };
        let [far, _] = place.depth;
        // The tiles the still map holds that any of `spheres` casts over.
        let under = |spheres: &[Vec4]| -> Tiles {
            let mut tiles = [0; TILES];
            for &sphere in spheres {
                if let Some(over) = cascades.tiles_under(i, place.origin, far, sphere) {
                    mark(&mut tiles, over);
                }
            }
            std::array::from_fn(|row| tiles[row] & self.held[row])
        };
        let movers = under(moved.movers);
        if count(&movers) == 0 {
            return none;
        }
        let copied = if held {
            let moved = under(moved.moved);
            std::array::from_fn(|row| drawn[row] | moved[row])
        } else {
            self.held
        };
        let drawn = std::array::from_fn(|row| copied[row] & movers[row]);
        (
            Some(Moving { copied, drawn }),
            Self {
                moving: true,
                ..self
            },
        )
    }
}

/// How many tiles `tiles` has.
fn count(tiles: &Tiles) -> u32 {
    tiles.iter().map(|row| row.count_ones()).sum()
}

/// The bits of a row's tiles from `first` to `last`, each counted on past the row's end, where it
/// comes round. As `tiles_across` in `shaders/culling.slang`.
fn across(first: u32, last: u32) -> u32 {
    let more = last - first;
    if more >= TILES as u32 - 1 {
        return u32::MAX;
    }
    ((2 << more) - 1_u32).rotate_left(first % TILES as u32)
}

/// Takes the tiles from `first` to `last`, across then down, out of `tiles`. Each counts on past
/// the map's edge, where it comes round.
fn take(tiles: &mut Tiles, [first, last]: [[u32; 2]; 2]) {
    let bits = across(first[0], last[0]);
    for row in first[1]..=last[1].min(first[1] + TILES as u32 - 1) {
        tiles[row as usize % TILES] &= !bits;
    }
}

/// Adds the tiles from `first` to `last` to `tiles`, as [`take`] takes them out.
fn mark(tiles: &mut Tiles, [first, last]: [[u32; 2]; 2]) {
    let bits = across(first[0], last[0]);
    for row in first[1]..=last[1].min(first[1] + TILES as u32 - 1) {
        tiles[row as usize % TILES] |= bits;
    }
}

/// Calls `rect` with rectangles of texels that cover each of `tiles` once and nothing else, in a
/// map of `size` texels a side: each one's first texel, then its texels across and down.
///
/// A cascade's two maps hold a tile in one place, so the rectangles copy `tiles` from one into the
/// other.
pub(crate) fn rects(tiles: &Tiles, size: u32, mut rect: impl FnMut([u32; 2], [u32; 2])) {
    let tile = size / TILES as u32;
    let mut row = 0;
    while row < TILES {
        // Rows of the same tiles copy as one.
        let rows = tiles[row..].iter().take_while(|&&bits| bits == tiles[row]);
        let end = row + rows.count();
        let (bits, top, down) = (tiles[row], row as u32 * tile, (end - row) as u32 * tile);
        row = end;
        let mut column = 0;
        while column < TILES as u32 {
            if bits >> column & 1 == 0 {
                column += 1;
                continue;
            }
            let run = (!(bits >> column)).trailing_zeros();
            rect([column * tile, top], [run * tile, down]);
            column += run;
        }
    }
}

/// A stretch of a kept map that a pass draws a box's tiles into, on one side of each of the
/// box's edges through the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    /// The map's texels the pass keeps to: the first, then how many across and down.
    pub(crate) first: [u32; 2],
    pub(crate) size: [u32; 2],
    /// The map's texel the box's first texel falls on for this stretch, across and down. It's
    /// before the map's first where the stretch is of the part of the box that comes round.
    pub(crate) origin: [i64; 2],
}

/// Calls `piece` with each stretch of a map that some of `tiles` are in, bounding them. The map
/// is `size` texels a side and holds the box's first texel at `origin`, a tile's first.
///
/// The box's edges cut the map in up to four stretches. Within one, the box's texels are in the
/// map's order, so one viewport draws them.
pub(crate) fn pieces(tiles: &Tiles, origin: [u32; 2], size: u32, mut piece: impl FnMut(Piece)) {
    let tile = size / TILES as u32;
    let [across, down] = origin.map(|origin| origin / tile);
    // The map's columns from the box's first on, then those before it, where the box comes
    // round. Rows likewise.
    let from = u32::MAX << across;
    for (round_down, rows) in [down..TILES as u32, 0..down].into_iter().enumerate() {
        for (round_across, columns) in [from, !from].into_iter().enumerate() {
            let in_piece = |row: u32| tiles[row as usize] & columns;
            let mut rows = rows.clone().filter(|&row| in_piece(row) != 0);
            let bits = rows.clone().fold(0, |bits, row| bits | in_piece(row));
            let Some(top) = rows.next() else {
                continue;
            };
            let bottom = rows.next_back().unwrap_or(top);
            let (left, right) = (bits.trailing_zeros(), 31 - bits.leading_zeros());
            let round = [round_across, round_down].map(|round| round as i64 * i64::from(size));
            piece(Piece {
                first: [left * tile, top * tile],
                size: [(right - left + 1) * tile, (bottom - top + 1) * tile],
                origin: [0, 1].map(|axis| i64::from(origin[axis]) - round[axis]),
            });
        }
    }
}

/// A rectangle of texels copied from the scratch map into a kept map: where it's from, where it
/// goes and its size, each across then down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Copy {
    pub(crate) from: [u32; 2],
    pub(crate) to: [u32; 2],
    pub(crate) size: [u32; 2],
}

/// Calls `copy` with each rectangle that takes `tiles`' texels from a scratch map, drawn with
/// the box at its first texel, into a map of `size` texels a side holding the box's first texel at
/// `origin`.
///
/// The rectangles cover each tile once and nothing else. A tile the box's edge passes through is
/// in pieces in the scratch map, one per side of the box.
pub(crate) fn copies(tiles: &Tiles, origin: [u32; 2], size: u32, mut copy: impl FnMut(Copy)) {
    let tile = size / TILES as u32;
    // A stretch of the map's texels along one axis, cut where the box's first texel is: each
    // piece is a stretch of the scratch map's too.
    let pieces = |from: u32, to: u32, origin: u32| {
        let cut = if from < origin && origin < to {
            origin
        } else {
            to
        };
        [(from, cut), (cut, to)]
            .map(|(from, to)| (from < to).then_some((from, to, (from + size - origin) % size)))
    };
    let mut row = 0;
    while row < TILES {
        // Rows of the same tiles copy as one.
        let rows = tiles[row..].iter().take_while(|&&bits| bits == tiles[row]);
        let end = row + rows.count();
        let (bits, down) = (tiles[row], [row as u32 * tile, end as u32 * tile]);
        row = end;
        let mut column = 0;
        while column < TILES as u32 {
            if bits >> column & 1 == 0 {
                column += 1;
                continue;
            }
            let run = (!(bits >> column)).trailing_zeros();
            let across = [column * tile, (column + run) * tile];
            column += run;
            for (to_y, end_y, from_y) in pieces(down[0], down[1], origin[1]).into_iter().flatten() {
                let columns = pieces(across[0], across[1], origin[0]);
                for (to_x, end_x, from_x) in columns.into_iter().flatten() {
                    copy(Copy {
                        from: [from_x, from_y],
                        to: [to_x, to_y],
                        size: [end_x - to_x, end_y - to_y],
                    });
                }
            }
        }
    }
}

/// The texels of the scratch map that [`copies`] takes `tiles`' texels from: the first, and how
/// many across and down. The rest of the scratch map needn't be drawn.
///
/// `tiles` are of a map of `size` texels a side that holds the box's first texel at `origin`, a
/// tile's first.
///
/// # Panics
///
/// - If `tiles` has none.
pub(crate) fn bounds(tiles: &Tiles, origin: [u32; 2], size: u32) -> ([u32; 2], [u32; 2]) {
    let tile = size / TILES as u32;
    let [across, down] = origin.map(|origin| origin / tile);
    // A row of the box's tiles: the map's row that far past the box's first, turned back by the
    // box's first column.
    let in_box = |row: u32| tiles[((row + down) % TILES as u32) as usize].rotate_right(across);
    let mut rows = (0..TILES as u32).filter(|&row| in_box(row) != 0);
    let columns = rows.clone().fold(0, |columns, row| columns | in_box(row));
    let top = rows.next().expect("a map drawn in part has a tile to draw");
    let bottom = rows.next_back().unwrap_or(top);
    let (left, right) = (columns.trailing_zeros(), 31 - columns.leading_zeros());
    (
        [left * tile, top * tile],
        [(right - left + 1) * tile, (bottom - top + 1) * tile],
    )
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::f32::consts::FRAC_PI_3;

    use gg_core::math::{Quat, Vec3, libm};

    use super::*;
    use crate::{Projection, Viewpoint};

    /// Texels a side of the tests' maps: 8 a tile.
    const SIZE: u32 = 256;

    fn looking(position: Vec3, rotation: Quat) -> Viewpoint {
        Viewpoint {
            position: position.as_dvec3(),
            rotation,
            projection: Projection::Perspective {
                fov: FRAC_PI_3,
                near: 0.1,
            },
        }
    }

    fn fitted(direction: Vec3, viewpoint: &Viewpoint) -> Cascades {
        let caster = (0, direction.normalize(), 60.0);
        Cascades::fit_sized(caster, viewpoint, 16.0 / 9.0, SIZE, 0.0, 8.0)
            .expect("the view sees them")
    }

    /// What a texel of a still map holds: the grid's texel drawn there, the version of what held
    /// still over it then, and the version of what moved over it, in a map drawn afresh with it.
    type Still = ([i64; 2], u32, Option<u32>);

    /// A cascade's maps as a renderer keeps them.
    struct Map {
        still: Vec<Option<Still>>,
        /// Each texel of the moving map: what it took from the still map, and the version of what
        /// moved over it as drawn there since.
        moving: Vec<Option<(Still, Option<u32>)>>,
        /// How often what holds still over each texel of the grid has changed; 0 if absent. The
        /// next field counts what moves, likewise.
        versions: HashMap<[i64; 2], u32>,
        moved: HashMap<[i64; 2], u32>,
        /// The grid's texels that something moves over.
        movers: HashSet<[i64; 2]>,
    }

    /// The grid's texels of cascade `i` under the world sphere `caster`.
    fn under(cascades: &Cascades, i: usize, caster: Vec4) -> impl Iterator<Item = [i64; 2]> {
        let texel = cascades.texel(i);
        let center = (cascades.light_from_world).transform_point3(caster.truncate());
        let reach = (caster.w / texel).ceil() as i64;
        let middle = [
            (center.x / texel).floor() as i64,
            (-center.y / texel).floor() as i64,
        ];
        (-reach..=reach)
            .flat_map(move |y| (-reach..=reach).map(move |x| [middle[0] + x, middle[1] + y]))
    }

    impl Map {
        fn new() -> Self {
            Self {
                still: vec![None; (SIZE * SIZE) as usize],
                moving: vec![None; (SIZE * SIZE) as usize],
                versions: HashMap::new(),
                moved: HashMap::new(),
                movers: HashSet::new(),
            }
        }

        /// The grid's texel in column `c` and row `r` of cascade `i`'s box.
        fn grid(cascades: &Cascades, i: usize, [c, r]: [u32; 2]) -> [i64; 2] {
            [
                cascades.at[i][0] + i64::from(c),
                cascades.at[i][1] + i64::from(r),
            ]
        }

        /// What holds still over the box's texel `at`, as drawn now.
        fn drawn(&self, cascades: &Cascades, i: usize, at: [u32; 2]) -> Still {
            let grid = Self::grid(cascades, i, at);
            (grid, self.versions.get(&grid).copied().unwrap_or(0), None)
        }

        /// What moves over the grid's texel `grid`, as drawn now, if anything does.
        fn moves(&self, grid: [i64; 2]) -> Option<u32> {
            (self.movers.contains(&grid)).then(|| self.moved.get(&grid).copied().unwrap_or(0))
        }

        /// The map's texel holding the box's texel `[c, r]`.
        fn held(cascades: &Cascades, i: usize, [c, r]: [u32; 2]) -> usize {
            let [x, y] = cascades.placed[i].origin;
            (((r + y) % SIZE) * SIZE + (c + x) % SIZE) as usize
        }

        /// Whether the map's texel `to` is in one of `tiles`.
        fn in_tiles(tiles: &Tiles, to: usize) -> bool {
            let tile = SIZE / TILES as u32;
            let (x, y) = (to as u32 % SIZE / tile, to as u32 / SIZE / tile);
            tiles[y as usize] >> x & 1 == 1
        }

        /// Does to the still map what a frame's `redraw` of cascade `i` does.
        fn draw(&mut self, cascades: &Cascades, i: usize, redraw: Redraw) {
            let texels = || (0..SIZE).flat_map(|r| (0..SIZE).map(move |c| [c, r]));
            let tile = SIZE / TILES as u32;
            match redraw {
                Redraw::Hold => {}
                Redraw::Fresh => {
                    assert_eq!(cascades.placed[i], Place::first(cascades.spheres[i]));
                    self.still.fill(None);
                    for at in texels() {
                        let [c, r] = at;
                        if !cascades.outside(i, [c, c + 1], [r, r + 1], 0) {
                            // Afresh, a map takes what moves too.
                            let (grid, version, _) = self.drawn(cascades, i, at);
                            self.still[Self::held(cascades, i, at)] =
                                Some((grid, version, self.moves(grid)));
                        }
                    }
                }
                Redraw::Whole(tiles) => {
                    assert_eq!(cascades.placed[i].origin, [0; 2]);
                    self.still.fill(None);
                    for at in texels() {
                        let [c, r] = at.map(|texel| texel / tile);
                        if tiles[r as usize] >> c & 1 == 1 {
                            self.still[Self::held(cascades, i, at)] =
                                Some(self.drawn(cascades, i, at));
                        }
                    }
                }
                Redraw::Part(tiles) => {
                    let mut written = vec![false; self.still.len()];
                    // The copies take texels from all over the scratch map's drawn part, and
                    // from nowhere else.
                    let (first, extent) = bounds(&tiles, cascades.placed[i].origin, SIZE);
                    let mut taken = [[u32::MAX; 2], [0; 2]];
                    copies(&tiles, cascades.placed[i].origin, SIZE, |copy| {
                        let end = [copy.from[0] + copy.size[0], copy.from[1] + copy.size[1]];
                        taken[0] = [taken[0][0].min(copy.from[0]), taken[0][1].min(copy.from[1])];
                        taken[1] = [taken[1][0].max(end[0]), taken[1][1].max(end[1])];
                        for y in 0..copy.size[1] {
                            for x in 0..copy.size[0] {
                                let from = [copy.from[0] + x, copy.from[1] + y];
                                let to = ((copy.to[1] + y) * SIZE + copy.to[0] + x) as usize;
                                assert_eq!(to, Self::held(cascades, i, from), "{copy:?}");
                                assert!(!written[to], "{copy:?} copies a texel again");
                                written[to] = true;
                                self.still[to] = Some(self.drawn(cascades, i, from));
                            }
                        }
                    });
                    let end = [first[0] + extent[0], first[1] + extent[1]];
                    assert_eq!(taken, [first, end], "the scratch map's drawn part");
                    // Each tile's texels, and no other.
                    for (to, &written) in written.iter().enumerate() {
                        assert_eq!(written, Self::in_tiles(&tiles, to), "texel {to}");
                    }
                }
            }
        }

        /// Does to the moving map what a frame's `moving` of cascade `i` does, once its still
        /// map is drawn.
        fn draw_over(&mut self, cascades: &Cascades, i: usize, moving: Option<Moving>) {
            let Some(Moving { copied, drawn }) = moving else {
                return;
            };
            let within = (0..TILES).all(|row| drawn[row] & !copied[row] == 0);
            assert!(within, "what moves is drawn over tiles just copied");
            // The rectangles copy each tile's texels once, and no other.
            let mut written = vec![false; self.moving.len()];
            rects(&copied, SIZE, |first, size| {
                for y in first[1]..first[1] + size[1] {
                    for x in first[0]..first[0] + size[0] {
                        let to = (y * SIZE + x) as usize;
                        assert!(!written[to], "texel {x}, {y} is copied again");
                        written[to] = true;
                        self.moving[to] = self.still[to].map(|still| (still, None));
                    }
                }
            });
            for (to, &written) in written.iter().enumerate() {
                assert_eq!(written, Self::in_tiles(&copied, to), "texel {to}");
            }
            // The stretches bound the tiles drawn over, each of which is in one. A stretch's
            // texels are the box's, from where it places the box's first.
            let mut drawn_over = vec![false; self.moving.len()];
            let mut count = 0;
            pieces(&drawn, cascades.placed[i].origin, SIZE, |piece| {
                count += 1;
                for y in piece.first[1]..piece.first[1] + piece.size[1] {
                    for x in piece.first[0]..piece.first[0] + piece.size[0] {
                        let at = [
                            i64::from(x) - piece.origin[0],
                            i64::from(y) - piece.origin[1],
                        ];
                        let in_box = at.iter().all(|at| (0..i64::from(SIZE)).contains(at));
                        assert!(in_box, "{piece:?} holds texel {x}, {y}, off the box");
                        let at = at.map(|at| at as u32);
                        let to = (y * SIZE + x) as usize;
                        assert_eq!(to, Self::held(cascades, i, at), "{piece:?}");
                        assert!(!drawn_over[to], "{piece:?} draws over a texel again");
                        drawn_over[to] = true;
                        // What moves over a tile drawn over is drawn. Past those tiles it may
                        // be, and changes nothing that the view reads.
                        let moves = self.moves(Self::grid(cascades, i, at));
                        if Self::in_tiles(&drawn, to)
                            && let (Some(held), Some(moves)) = (&mut self.moving[to], moves)
                        {
                            held.1 = Some(moves);
                        }
                    }
                }
            });
            assert!(count <= 4, "{count} stretches");
            for (to, &drawn_over) in drawn_over.iter().enumerate() {
                assert!(drawn_over || !Self::in_tiles(&drawn, to), "texel {to}");
            }
        }

        /// Checks that the map of cascade `i` that the view reads after `step` holds every texel
        /// of the box the view reads, as drawn now: what holds still, with what moves over it.
        fn check(&self, cascades: &Cascades, i: usize, step: Step, what: &str) {
            for r in 0..SIZE {
                for c in 0..SIZE {
                    if cascades.outside(i, [c, c + 1], [r, r + 1], 0) {
                        continue;
                    }
                    let to = Self::held(cascades, i, [c, r]);
                    let (grid, version, _) = self.drawn(cascades, i, [c, r]);
                    let moves = self.moves(grid);
                    let what = format!("{what}: cascade {i}, texel {c}, {r}");
                    match step.moving {
                        None => {
                            assert_eq!(self.still[to], Some((grid, version, moves)), "{what}");
                        }
                        Some(_) => {
                            let held = Some(((grid, version, None), moves));
                            assert_eq!(self.moving[to], held, "{what}, moving");
                        }
                    }
                }
            }
        }

        /// Notes that what holds still inside the world sphere `caster` changed.
        fn change(&mut self, cascades: &Cascades, i: usize, caster: Vec4) {
            for grid in under(cascades, i, caster) {
                *self.versions.entry(grid).or_insert(0) += 1;
            }
        }
    }

    /// A renderer's maps, its cache, what moved in the frame they hold, and how often each kind
    /// of redraw ran.
    struct Kept {
        cache: Cache,
        maps: [Map; MAPS],
        movers: Vec<Vec4>,
        counts: [u32; 4],
    }

    impl Kept {
        fn new() -> Self {
            Self {
                cache: Cache::default(),
                maps: std::array::from_fn(|_| Map::new()),
                movers: Vec::new(),
                counts: [0; 4],
            }
        }

        /// Draws a frame from `direction`'s light at `viewpoint`, after what holds still inside
        /// `moved` changed, with what moved before moving as it did. Checks the maps, and returns
        /// each still map's redraw.
        fn frame(
            &mut self,
            direction: Vec3,
            viewpoint: &Viewpoint,
            moved: Option<&[Vec4]>,
            what: &str,
        ) -> [Redraw; MAPS] {
            let movers = self.movers.clone();
            (self.frame_moving(direction, viewpoint, moved, &movers, what)).map(|step| step.still)
        }

        /// [`Kept::frame`], with `movers` moving in place of what moved before: each is what the
        /// one in its place became, and those past the others came or went. Returns each
        /// cascade's step.
        fn frame_moving(
            &mut self,
            direction: Vec3,
            viewpoint: &Viewpoint,
            still: Option<&[Vec4]>,
            movers: &[Vec4],
            what: &str,
        ) -> [Step; MAPS] {
            let mut cascades = fitted(direction, viewpoint);
            // Where each that came, went or moved was, and where it is.
            let most = movers.len().max(self.movers.len());
            let pairs = (0..most).map(|k| (self.movers.get(k), movers.get(k)));
            let changed: Vec<Vec4> = pairs
                .filter(|(was, is)| was != is)
                .flat_map(|(was, is)| [was, is].into_iter().flatten().copied())
                .collect();
            for (i, map) in self.maps.iter_mut().enumerate() {
                for &caster in still.unwrap_or_default() {
                    map.change(&cascades, i, caster);
                }
                for &caster in &changed {
                    for grid in under(&cascades, i, caster) {
                        *map.moved.entry(grid).or_insert(0) += 1;
                    }
                }
                map.movers.clear();
                // What moves casts nothing past the cascades.
                for &caster in movers.iter().filter(|_| i < CASCADES) {
                    map.movers.extend(under(&cascades, i, caster));
                }
            }
            self.movers = movers.to_vec();
            let moved = still.map(|still| Moved {
                still,
                moved: &changed,
                movers,
                ..Moved::default()
            });
            let steps = self.cache.plan(&mut cascades, moved);
            self.cache.commit();
            for (i, (map, &step)) in self.maps.iter_mut().zip(&steps).enumerate() {
                map.draw(&cascades, i, step.still);
                map.draw_over(&cascades, i, step.moving);
                map.check(&cascades, i, step, what);
                self.counts[match step.still {
                    Redraw::Hold => 0,
                    Redraw::Fresh => 1,
                    Redraw::Whole(_) => 2,
                    Redraw::Part(_) => 3,
                }] += 1;
            }
            steps
        }
    }

    const SUN: Vec3 = Vec3::new(0.3, -1.0, 0.2);

    /// A stretch of tiles sets its bits, round the row's end and round the map's bottom.
    #[test]
    fn tiles_past_a_maps_edge_come_round() {
        assert_eq!(across(0, 0), 1);
        assert_eq!(across(3, 5), 0b111000);
        assert_eq!(across(30, 33), 0xC000_0003);
        assert_eq!(across(34, 34), 0b100);
        assert_eq!(across(0, 31), u32::MAX);
        assert_eq!(across(7, 63), u32::MAX);
        let mut tiles = [u32::MAX; TILES];
        take(&mut tiles, [[31, 30], [32, 33]]);
        let expected: Tiles = std::array::from_fn(|row| match row {
            30 | 31 | 0 | 1 => 0x7FFF_FFFE,
            _ => u32::MAX,
        });
        assert_eq!(tiles, expected);
    }

    /// A view that holds still draws its maps afresh, then whole, then not at all.
    #[test]
    fn a_still_view_draws_its_maps_twice_then_holds_them() {
        let mut kept = Kept::new();
        let view = looking(Vec3::new(1.0, 2.0, 3.0), Quat::from_rotation_y(0.4));
        assert_eq!(
            kept.frame(SUN, &view, Some(&[]), "first"),
            [Redraw::Fresh; MAPS]
        );
        let second = kept.frame(SUN, &view, Some(&[]), "second");
        assert!(
            second
                .iter()
                .all(|redraw| matches!(redraw, Redraw::Whole(_))),
            "{second:?}"
        );
        for frame in 0..3 {
            assert_eq!(
                kept.frame(SUN, &view, Some(&[]), "still"),
                [Redraw::Hold; MAPS],
                "frame {frame}"
            );
        }
    }

    /// As the view moves and turns, each map holds every texel the view reads, as drawn from
    /// where the box is now. A map is drawn in part on fewer frames than it's held, and never
    /// whole again for a move of a few texels.
    #[test]
    fn maps_follow_a_view_that_moves_and_turns() {
        let mut kept = Kept::new();
        let mut position = Vec3::new(-3.0, 1.5, 4.0);
        let mut turn = 0.0_f32;
        let view = |position, turn: f32| {
            looking(
                position,
                Quat::from_rotation_y(turn) * Quat::from_rotation_x(-0.3),
            )
        };
        kept.frame(SUN, &view(position, turn), Some(&[]), "first");
        kept.frame(SUN, &view(position, turn), Some(&[]), "second");
        kept.counts = [0; 4];
        for frame in 0..48 {
            // Forward and sideways, by less than the nearest cascade's texel and by many.
            let step = [0.001, 0.02, 0.11, 0.4][frame % 4];
            position += Vec3::new(0.7, 0.1, -0.5) * step * if frame >= 24 { -1.3 } else { 1.0 };
            turn += [0.0, 0.004, -0.01][frame % 3];
            let what = format!("frame {frame}");
            kept.frame(SUN, &view(position, turn), Some(&[]), &what);
        }
        let [hold, fresh, whole, part] = kept.counts;
        assert_eq!(fresh, 0, "{:?}", kept.counts);
        assert!(
            whole <= 8 && part > 0 && 3 * part < hold,
            "{:?}",
            kept.counts
        );
    }

    /// A view that moves steadily draws a map once per tile's width it moves by, at most, and
    /// holds it between. The farther cascades' tiles are wider, so their maps are drawn less.
    #[test]
    fn a_map_is_drawn_once_per_tile_its_view_crosses() {
        let mut kept = Kept::new();
        let view = |x: f32| looking(Vec3::new(x, 1.5, 0.0), Quat::from_rotation_y(0.3));
        kept.frame(SUN, &view(0.0), Some(&[]), "first");
        kept.frame(SUN, &view(0.0), Some(&[]), "second");
        // A sixteenth of the nearest cascade's tile a frame, over four of its tiles.
        let tile = fitted(SUN, &view(0.0)).texel(0) * (SIZE / TILES as u32) as f32;
        let mut parts = [0; MAPS];
        for frame in 1..=64 {
            let x = frame as f32 * tile / 16.0;
            let redraws = kept.frame(SUN, &view(x), Some(&[]), &format!("frame {frame}"));
            for (parts, redraw) in parts.iter_mut().zip(redraws) {
                assert!(
                    matches!(redraw, Redraw::Hold | Redraw::Part(_)),
                    "{redraw:?}"
                );
                *parts += u32::from(redraw != Redraw::Hold);
            }
        }
        assert!((1..=5).contains(&parts[0]), "{parts:?}");
        assert!(parts.is_sorted_by(|near, far| near >= far), "{parts:?}");
        assert!(parts[3] <= 1, "{parts:?}");
    }

    /// A view that jumps farther than a map is wide, or along the light past the depths the map
    /// keeps, draws the map whole again. Its other maps go on.
    #[test]
    fn a_view_that_jumps_draws_its_maps_whole() {
        let mut kept = Kept::new();
        let view = |position| looking(position, Quat::from_rotation_y(-1.0));
        kept.frame(SUN, &view(Vec3::ZERO), Some(&[]), "first");
        kept.frame(SUN, &view(Vec3::ZERO), Some(&[]), "second");
        let far = kept.frame(SUN, &view(Vec3::new(500.0, 0.0, 300.0)), Some(&[]), "far");
        let (cascades, past) = far.split_at(CASCADES);
        assert!(
            (cascades.iter()).all(|redraw| matches!(redraw, Redraw::Whole(_)))
                && matches!(past, [Redraw::Part(_)]),
            "{far:?}"
        );
        // Toward the light, a map's depths have room for it.
        let toward = Vec3::new(500.0, 0.0, 300.0) - SUN.normalize() * 6.0;
        let nearer = kept.frame(SUN, &view(toward), Some(&[]), "toward the light");
        assert_eq!(nearer, [Redraw::Hold; MAPS]);
        // Away from it, the nearest sphere leaves its map's depths first.
        let away = Vec3::new(500.0, 0.0, 300.0) + SUN.normalize() * 12.0;
        let farther = kept.frame(SUN, &view(away), Some(&[]), "away from the light");
        assert!(matches!(farther[0], Redraw::Whole(_)), "{farther:?}");
        assert_eq!(farther[3], Redraw::Hold, "{farther:?}");
    }

    /// What holds still and comes or goes is drawn again where it was and where it is, in the
    /// cascades it casts in, and nowhere else.
    #[test]
    fn a_still_caster_that_comes_or_goes_redraws_only_the_tiles_under_it() {
        let mut kept = Kept::new();
        let view = looking(Vec3::new(0.0, 2.0, 0.0), Quat::IDENTITY);
        kept.frame(SUN, &view, Some(&[]), "first");
        kept.frame(SUN, &view, Some(&[]), "second");
        // Ahead of the view, 20 away: in the far cascades' boxes.
        let moved = [
            Vec3::new(0.5, 0.0, -20.0).extend(0.6),
            Vec3::new(0.9, 0.0, -20.2).extend(0.6),
        ];
        let redraws = kept.frame(SUN, &view, Some(&moved), "moved");
        let drawn = |redraw: &Redraw| match redraw {
            Redraw::Part(tiles) => count(tiles),
            Redraw::Hold => 0,
            other => panic!("{other:?}"),
        };
        let tiles = redraws.each_ref().map(drawn);
        assert!(
            tiles[3] > 0 && tiles.iter().all(|&tiles| tiles <= 64),
            "{tiles:?}"
        );
        assert_eq!(
            kept.frame(SUN, &view, Some(&[]), "after"),
            [Redraw::Hold; MAPS]
        );
        // Behind the view, outside its outline: the tiles go, and nothing is drawn for it.
        let behind = [Vec3::new(0.0, 0.0, 30.0).extend(0.6)];
        let unseen = kept.frame(SUN, &view, Some(&behind), "behind");
        assert_eq!(unseen[0], Redraw::Hold, "{unseen:?}");
    }

    /// What moves is drawn over a copy of the still maps' tiles under it, in the cascades it's
    /// over. No still map is drawn for it: not as it comes, moves, holds or goes.
    #[test]
    fn what_moves_is_drawn_over_copies_of_the_still_maps_tiles() {
        let mut kept = Kept::new();
        let view = looking(Vec3::new(0.0, 2.0, 0.0), Quat::IDENTITY);
        kept.frame(SUN, &view, Some(&[]), "first");
        kept.frame(SUN, &view, Some(&[]), "second");
        // Ahead of the view, 20 away: in the far cascades' boxes.
        let at = |x: f32| Vec3::new(x, 0.0, -20.0).extend(0.6);
        let over = |steps: [Step; MAPS]| {
            steps.map(|step| {
                assert_eq!(step.still, Redraw::Hold, "{steps:?}");
                let moving = step.moving?;
                Some((count(&moving.copied), count(&moving.drawn)))
            })
        };
        // As it comes, each cascade it's over takes all that its still map holds.
        let came = over(kept.frame_moving(SUN, &view, Some(&[]), &[at(0.0)], "came"));
        let (copied, drawn) = came[3].expect("it's over the farthest cascade");
        assert!(copied > 64 && (1..=16).contains(&drawn), "{came:?}");
        // As it moves, each takes only the tiles under where it was and where it is.
        for step in 1..=12 {
            let x = step as f32 * 0.3;
            let what = format!("step {step}");
            let moved = over(kept.frame_moving(SUN, &view, Some(&[]), &[at(x)], &what));
            for (cascade, (was, is)) in came.iter().zip(&moved).enumerate() {
                assert_eq!(was.is_some(), is.is_some(), "{what}: cascade {cascade}");
                if let Some((copied, drawn)) = *is {
                    assert!(
                        drawn > 0 && drawn <= copied && copied <= 64,
                        "{what}: {moved:?}"
                    );
                }
            }
        }
        // Holding where it is, it costs nothing, and a second one costs its own tiles.
        let movers = [at(12.0 * 0.3), Vec3::new(-2.0, 0.0, -30.0).extend(0.4)];
        let held = over(kept.frame_moving(SUN, &view, Some(&[]), &movers[..1], "held"));
        assert_eq!(held, came.map(|over| over.map(|_| (0, 0))));
        let second = over(kept.frame_moving(SUN, &view, Some(&[]), &movers, "a second"));
        let (copied, drawn) = second[3].expect("they're over the farthest cascade");
        assert!((1..=16).contains(&copied) && drawn == copied, "{second:?}");
        // Once they go, the view reads the still maps again.
        let gone = over(kept.frame_moving(SUN, &view, Some(&[]), &[], "gone"));
        assert_eq!(gone, [None; MAPS]);
    }

    /// What moves stays right over maps that follow a view moving and turning, where it crosses
    /// the maps' edges, and as it comes to hold still or starts to move.
    #[test]
    fn what_moves_follows_a_view_that_moves_and_turns() {
        let mut kept = Kept::new();
        let view = |frame: usize| {
            let t = frame as f32;
            let position = Vec3::new(-3.0 + t * 0.21, 1.5, 4.0 - t * 0.15);
            let turn = Quat::from_rotation_y(t * 0.013) * Quat::from_rotation_x(-0.3);
            looking(position, turn)
        };
        kept.frame(SUN, &view(0), Some(&[]), "first");
        kept.frame(SUN, &view(0), Some(&[]), "second");
        kept.counts = [0; 4];
        // One circles near the view, one crosses far ahead of it, and one stands near until it
        // moves off.
        let near = |t: f32| {
            let round = Vec3::new(libm::sinf(t), 0.0, libm::cosf(t));
            (Vec3::new(-2.0 + t * 0.2, 0.5, 1.0) + round).extend(0.5)
        };
        let far = |t: f32| Vec3::new(-20.0 + t, 0.0, -25.0 + t * 0.2).extend(1.5);
        let stands = Vec3::new(0.0, 0.5, 1.0).extend(0.7);
        let mut layered = 0;
        for frame in 1..=60 {
            let t = frame as f32;
            let what = format!("frame {frame}");
            let (still, movers): (&[Vec4], Vec<Vec4>) = match frame {
                // The near one holds still for a while, as one of what holds still.
                20 => (&[near(19.0)], vec![far(t)]),
                21..30 => (&[], vec![far(t)]),
                30 => (&[near(19.0)], vec![far(t), near(19.0)]),
                // What stood starts to move.
                40 => (&[stands], vec![far(t), near(19.0), stands + Vec4::X * 0.1]),
                41.. => {
                    let off = stands + Vec4::X * (t - 39.0) * 0.1;
                    (&[], vec![far(t), near(19.0), off])
                }
                _ => (&[], vec![far(t), near(t)]),
            };
            let steps = kept.frame_moving(SUN, &view(frame), Some(still), &movers, &what);
            layered += steps.iter().filter(|step| step.moving.is_some()).count();
        }
        let [hold, fresh, whole, part] = kept.counts;
        assert_eq!(fresh, 0, "{:?}", kept.counts);
        assert!(whole <= 8 && part < hold, "{:?}", kept.counts);
        assert!(
            layered > 60,
            "{layered} maps read with what moves over them"
        );
    }

    /// The box's edges cut a map in four stretches, and tiles round the map's texel that holds
    /// the box's first are in each: those of the part of the box that comes round are drawn from
    /// before the map's first texel.
    #[test]
    fn tiles_round_a_boxs_first_texel_are_drawn_a_stretch_each() {
        let tile = SIZE / TILES as u32;
        let origin = [5 * tile, 30 * tile];
        let mut tiles = [0; TILES];
        for row in &mut tiles[28..32] {
            *row = 0b1111 << 3;
        }
        let mut found = Vec::new();
        pieces(&tiles, origin, SIZE, |piece| found.push(piece));
        let (size, round) = ([2 * tile; 2], i64::from(SIZE));
        let [x, y] = origin.map(i64::from);
        let piece = |first: [u32; 2], origin| Piece {
            first: first.map(|first| first * tile),
            size,
            origin,
        };
        let expected = [
            piece([5, 30], [x, y]),
            piece([3, 30], [x - round, y]),
            piece([5, 28], [x, y - round]),
            piece([3, 28], [x - round, y - round]),
        ];
        assert_eq!(found, expected);
        // A box at the map's first texel is one stretch, which bounds its tiles.
        found.clear();
        pieces(&tiles, [0; 2], SIZE, |piece| found.push(piece));
        let whole = Piece {
            first: [3 * tile, 28 * tile],
            size: [4 * tile; 2],
            origin: [0; 2],
        };
        assert_eq!(found, [whole]);
        pieces(&[0; TILES], origin, SIZE, |piece| {
            panic!("{piece:?} of no tiles")
        });
    }

    /// A frame that anything may have changed in, or whose light turned, draws every map afresh,
    /// and the next draws them whole.
    #[test]
    fn a_change_to_everything_draws_the_maps_afresh() {
        let mut kept = Kept::new();
        let view = looking(Vec3::new(0.0, 2.0, 0.0), Quat::IDENTITY);
        for frame in 0..3 {
            kept.frame(SUN, &view, Some(&[]), &format!("frame {frame}"));
        }
        assert_eq!(
            kept.frame(SUN, &view, None, "anything"),
            [Redraw::Fresh; MAPS]
        );
        kept.frame(SUN, &view, Some(&[]), "after anything");
        assert_eq!(
            kept.frame(SUN, &view, Some(&[]), "held"),
            [Redraw::Hold; MAPS]
        );
        let turned = Vec3::new(0.31, -1.0, 0.2);
        assert_eq!(
            kept.frame(turned, &view, Some(&[]), "turned"),
            [Redraw::Fresh; MAPS]
        );
        // A view that zooms changes its spheres' radii.
        let zoomed = Viewpoint {
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
            ..view
        };
        kept.frame(turned, &view, Some(&[]), "after the turn");
        assert_eq!(
            kept.frame(turned, &zoomed, Some(&[]), "zoomed"),
            [Redraw::Fresh; MAPS]
        );
    }

    /// A frame planned and never submitted leaves the maps as the last submitted frame left them.
    #[test]
    fn a_frame_that_isnt_submitted_changes_nothing() {
        let mut kept = Kept::new();
        let view = |x| looking(Vec3::new(x, 2.0, 0.0), Quat::IDENTITY);
        kept.frame(SUN, &view(0.0), Some(&[]), "first");
        kept.frame(SUN, &view(0.0), Some(&[]), "second");
        // Planned for a view elsewhere, then lost.
        let mut lost = fitted(SUN, &view(3.0));
        let planned = kept.cache.plan(&mut lost, Some(Moved::default()));
        assert!(planned.iter().any(|step| step.still != Redraw::Hold));
        // The next frame draws from what the maps hold, and the model's maps agree.
        kept.frame(SUN, &view(0.5), Some(&[]), "after the lost frame");
        kept.cache.forget();
        assert_eq!(
            kept.frame(SUN, &view(0.5), Some(&[]), "forgotten"),
            [Redraw::Fresh; MAPS]
        );
    }
}
